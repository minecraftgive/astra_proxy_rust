#!/usr/bin/env python3
"""Native Windows integration regressions.

Default (``core`` suite, unprivileged): IPC, Unicode/long paths, SOCKS5/HTTP,
64 KiB TCP+EOF, UDP 0..8192, isolated launcher+shutdown, local DIRECT+explicit
block+opt-out, reload+rollback.

Optional elevated/takeover suites (fold of legacy windows_*_regression scripts):
  --modes       WinINet system-proxy or Wintun host-route TUN integration
  --global-tun  Global split-default TUN routing, Fake-IP DNS, and recovery
  --tun-reuse   External Wintun adapter reuse and busy-session contention
"""
import argparse
import contextlib
import ctypes
from ctypes import wintypes
import hashlib
import http.server
import ipaddress
import json
import os
import pathlib
import platform
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import uuid

from astra_tools.net import Echo, EchoServer, UdpEcho, UdpEchoServer, exact, free_port, socks_connect, udp_probe
from astra_tools.platform import executable, interrupt, process_flags
from astra_tools.processes import wait_port
from astra_tools.windows import (
    Core,
    Origin,
    base,
    powershell,
    private_directory,
    proxy_state,
    upstream,
    wininet_get,
)
from astra_tools.workspace import ROOT, resolve_binary_dir

GLOBAL_PREFIXES = ('0.0.0.0/1', '128.0.0.0/1', '::/1', '8000::/1')
GLOBAL_POOL = ipaddress.ip_network('198.19.0.0/16')
GLOBAL_SUFFIX = 'suffix.astra.test'


def _is_admin():
    return os.name == 'nt' and bool(ctypes.windll.shell32.IsUserAnAdmin())


def _require_admin(message):
    if not _is_admin():
        raise PermissionError(message)


def _file_sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write_json(path, payload):
    path.write_text(json.dumps(payload, indent=2) + '\n', encoding='utf-8')


@contextlib.contextmanager
def _env_vars(**updates):
    previous = {key: os.environ.get(key) for key in updates}
    os.environ.update({key: str(value) for key, value in updates.items()})
    try:
        yield
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def _prepare_output_dir(directory, *, private=False):
    if private and not directory.exists() and _is_admin():
        directory.parent.mkdir(parents=True, exist_ok=True)
        private_directory(directory)
    else:
        directory.mkdir(parents=True, exist_ok=True)


def _wait_for(check, timeout, message):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(1)
    raise RuntimeError(message)


def _run_reported(output_dir, report, fn):
    try:
        fn(report)
        report['passed'] = True
        print(json.dumps(report, indent=2), flush=True)
    except Exception:
        report['error'] = traceback.format_exc()
        raise
    finally:
        _write_json(output_dir / 'result.json', report)


def run_core(args):
    binaries = args.bin_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='astra windows 中文 ') as td, contextlib.ExitStack() as stack:
        directory = pathlib.Path(td)
        # Exercise Windows path escaping, spaces, Unicode, and longer state paths.
        directory /= ('long state directory ' * 3).strip()
        directory.mkdir()
        echo = stack.enter_context(EchoServer(('127.0.0.1', 0), Echo))
        udp = stack.enter_context(UdpEchoServer(('127.0.0.1', 0), UdpEcho))
        for listener in (echo, udp):
            threading.Thread(target=listener.serve_forever, daemon=True).start()
            stack.callback(listener.shutdown)

        @contextlib.contextmanager
        def core(name, config):
            control = directory / (name + '.ctl')
            binary = str(binaries / executable(name))
            log_path = directory / (name + '.log')
            with log_path.open('w', encoding='utf-8') as log:
                child = subprocess.Popen(
                    [binary, str(config)],
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    env=dict(os.environ, ASTRA_CONTROL_SOCKET=str(control)),
                    **process_flags(),
                )
                try:
                    deadline = time.monotonic() + 15
                    while not control.exists():
                        if child.poll() is not None or time.monotonic() > deadline:
                            raise RuntimeError(log_path.read_text(encoding='utf-8'))
                        time.sleep(0.03)
                    yield child, log_path, control
                finally:
                    if child.poll() is None:
                        subprocess.run([binary, '--stop', str(control)], check=True, timeout=10)
                        child.wait(timeout=15)
                    assert child.returncode == 0, log_path.read_text(encoding='utf-8')
                    assert not control.exists(), 'management endpoint was not cleaned up'

        core_cfg = directory / 'core.toml'
        core_routing = directory / 'core.routing.toml'
        sp, hp = free_port(), free_port()

        def write_core(routing_body):
            core_cfg.write_text(
                f'socks5_listen="127.0.0.1:{sp}"\n'
                f'http_listen="127.0.0.1:{hp}"\n'
                'decision_cache_ttl_secs=0\n'
                'shutdown_timeout_secs=1\n',
                encoding='utf-8',
            )
            core_routing.write_text(routing_body, encoding='utf-8')

        write_core('default_action="direct"\n[[rules]]\nkind="domain_exact"\nvalue="blocked.test"\naction="block"\n')
        with core('astra-core', core_cfg) as (app, log, core_control):
            wait_port(sp, app, log)
            client, status = socks_connect(sp, '127.0.0.1', echo.server_address[1])
            with client:
                assert status == 0
                payload = bytes(range(256)) * 256
                client.sendall(payload)
                assert exact(client, len(payload)) == payload
                client.shutdown(socket.SHUT_WR)
                assert client.recv(1) == b''
            denied, status = socks_connect(sp, 'blocked.test', 443)
            denied.close()
            assert status == 2
            with socket.create_connection(('127.0.0.1', hp), timeout=5) as client:
                client.sendall(f'CONNECT 127.0.0.1:{echo.server_address[1]} HTTP/1.1\r\n\r\n'.encode())
                assert client.recv(1024).startswith(b'HTTP/1.1 200')
                client.sendall(b'http-echo')
                assert exact(client, 9) == b'http-echo'
            udp_probe(sp, udp.server_address[1], sizes=[0, 1, 4096, 8192], hosts=['127.0.0.1', 'localhost'])
            # A single core with companion routing must start with only astra-core present.
            only_core = directory / 'only core'
            only_core.mkdir()
            shutil.copy2(binaries / executable('astra-core'), only_core / executable('astra-core'))
            isolated = directory / 'isolated.toml'
            port = free_port()
            isolated.write_text(
                f'socks5_listen="127.0.0.1:{port}"\n'
                'shutdown_timeout_secs=1\n'
                '[[outbounds]]\n'
                'kind="socks5"\n'
                'tag="upstream"\n'
                f'server="127.0.0.1:{sp}"\n',
                encoding='utf-8',
            )
            (directory / 'isolated.routing.toml').write_text('default_action="proxy:upstream"\n', encoding='utf-8')
            launcher = [sys.executable, str(ROOT / 'scripts/astra.py'), '--bin-dir', str(only_core), '--config', str(isolated)]
            subprocess.run(launcher + ['--check'], check=True, timeout=15)
            with (directory / 'launcher.log').open('w', encoding='utf-8') as output:
                child = subprocess.Popen(launcher, stdout=output, stderr=subprocess.STDOUT, **process_flags())
                try:
                    wait_port(port, child, directory / 'launcher.log')
                    client, status = socks_connect(port, '127.0.0.1', echo.server_address[1])
                    with client:
                        assert status == 0
                        client.sendall(b'isolated-echo')
                        assert exact(client, 13) == b'isolated-echo'
                    udp_probe(port, udp.server_address[1], sizes=[1, 4096], hosts=['127.0.0.1'])
                finally:
                    if child.poll() is None:
                        interrupt(child)
                    assert child.wait(timeout=20) == 0, (directory / 'launcher.log').read_text(encoding='utf-8')
                # A forced launcher exit would leave its child bound here.
                with socket.socket() as probe:
                    probe.bind(('127.0.0.1', port))

            def reload_rules(settings):
                write_core('default_action="block"\n' + settings)
                subprocess.run([str(binaries / executable('astra-core')), '--reload', str(core_control)], check=True, timeout=10)

            def expect_local_status(expected, message):
                client, status = socks_connect(sp, '127.0.0.1', echo.server_address[1])
                with client:
                    assert status == expected, f'{message}: expected {expected}, got {status}'
                    if status == 0:
                        client.sendall(b'local-default')
                        assert exact(client, 13) == b'local-default'

            # Local DIRECT precedes the default action, while explicit rules
            # precede local DIRECT. Cache is disabled above, so each request
            # observes the acknowledged reload immediately.
            reload_rules('')
            expect_local_status(0, 'local DIRECT default was not preserved after reload')
            reload_rules('[[rules]]\nkind="ip_cidr"\nvalue="127.0.0.0/8"\naction="block"\n')
            expect_local_status(2, 'reloaded explicit local block was not applied')
            reload_rules('direct_local=false\n')
            expect_local_status(2, 'reloaded default block with local DIRECT disabled was not applied')
            # Failed candidate reload retains the working core configuration.
            core_cfg.write_text('invalid = [', encoding='utf-8')
            result = subprocess.run([str(binaries / executable('astra-core')), '--reload', str(core_control)], capture_output=True, timeout=10)
            assert result.returncode != 0
            assert app.poll() is None
            expect_local_status(2, 'failed core reload changed the active policy')
    print('PASS native Windows IPC, Unicode/long paths, SOCKS/HTTP, 64 KiB TCP+EOF, UDP 0..8192, isolated launcher+shutdown, local DIRECT+explicit block+opt-out, reload+rollback')


def _system_proxy_checks(args, directory):
    original = proxy_state()
    checks = []
    with upstream(False) as server, http.server.ThreadingHTTPServer(('127.0.0.1', 0), Origin) as origin:
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        port, http_port = free_port(), free_port()
        config = (
            base(server, port).replace(
                'shutdown_timeout_secs=1',
                f'http_listen="127.0.0.1:{http_port}"\nshutdown_timeout_secs=1',
            )
            + '\n[system_proxy]\n'
        )
        core = Core(args, directory, config, 'system-proxy')
        try:
            core.ready()
            active = proxy_state()
            assert active['flags'] == 3 and active['server'] == f'127.0.0.1:{http_port}', active
            assert not active['pac'] and core.journal.exists()
            body = wininet_get(f'http://system-proxy.astra.invalid:{origin.server_port}/wininet')
            assert body == b'astra-system-proxy:/wininet' + bytes(range(256)) * 256
            assert (1, 'system-proxy.astra.invalid', origin.server_port) in server.hits
            checks.append('actual WinINet PRECONFIG HTTP, 64 KiB streaming, takeover settings')
            certs = args.test_cert_dir.resolve() if args.test_cert_dir else directory / 'tls'
            if not certs.exists():
                subprocess.run(
                    [str(args.bin_dir / executable('astra-server-core')), '--generate-cert', str(certs), 'localhost'],
                    check=True,
                    capture_output=True,
                    timeout=10,
                )
            with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Origin) as secure:
                context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                context.load_cert_chain(certs / 'cert.pem', certs / 'key.pem')
                secure.socket = context.wrap_socket(secure.socket, server_side=True)
                threading.Thread(target=secure.serve_forever, daemon=True).start()
                try:
                    body = wininet_get(f'https://system-proxy.astra.invalid:{secure.server_port}/https')
                    assert body == b'astra-system-proxy:/https' + bytes(range(256)) * 256
                    assert (1, 'system-proxy.astra.invalid', secure.server_port) in server.hits
                finally:
                    secure.shutdown()
            checks.append('actual WinINet PRECONFIG HTTPS through CONNECT, 64 KiB TLS transfer')
            # Dedicated CONNECT tunnel traverses the same selected upstream.
            with socket.create_connection(('127.0.0.1', http_port), timeout=5) as stream:
                stream.sendall(
                    f'CONNECT system-proxy.astra.invalid:{origin.server_port} HTTP/1.1\r\n'
                    'Host: system-proxy.astra.invalid\r\n\r\n'.encode()
                )
                response = bytearray()
                while not response.endswith(b'\r\n\r\n'):
                    response.extend(exact(stream, 1))
                assert response.startswith(b'HTTP/1.1 200'), response
                stream.sendall(b'GET /connect HTTP/1.0\r\nHost: test\r\n\r\n')
                assert b'200 OK' in stream.recv(1024)
            checks.append('CONNECT tunnel')
            contender_cfg = config.replace(str(port), str(free_port()), 1).replace(f':{http_port}', f':{free_port()}')
            contender = Core(args, directory, contender_cfg, 'system-proxy-contender')
            try:
                assert contender.child.wait(timeout=15) != 0
                assert proxy_state() == active
            finally:
                contender.close()
            checks.append('exclusive takeover ownership')
            core.config.write_text(config.replace('[system_proxy]', ''), encoding='utf-8')
            assert core.command('--reload').returncode == 0
            assert proxy_state() == original and not core.journal.exists()
            core.config.write_text(config, encoding='utf-8')
            assert core.command('--reload').returncode == 0
            assert proxy_state() == active
            checks.append('hot reload disables/restores and re-enables takeover')
        finally:
            core.close()
            origin.shutdown()
        assert proxy_state() == original and not core.journal.exists(), 'normal shutdown did not restore settings'
        checks.append('normal shutdown restores original proxy/PAC/bypass/flags')
        # Crash recovery is an experimental opt-in; the default keeps no record.
        core = Core(args, directory, config + '\n[experimental]\nnetwork_recovery=true\n', 'system-proxy-crash')
        try:
            core.ready()
            core.child.kill()
            core.child.wait(timeout=10)
            assert core.journal.exists()
        finally:
            core.close()
        assert proxy_state() == original and not core.journal.exists(), 'crash recovery did not restore settings'
        checks.append('forced termination and durable recovery')
    return checks


def _soak_udp(targets, seconds):
    sequence = 0
    with contextlib.ExitStack() as resources:
        peers = []
        for host in targets:
            family = socket.AF_INET6 if ':' in host else socket.AF_INET
            udp = resources.enter_context(socket.socket(family, socket.SOCK_DGRAM))
            udp.settimeout(5)
            peers.append((udp, (host, 18082)))
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            sequence += 1
            data = sequence.to_bytes(8, 'big') + bytes([sequence % 251]) * (4096 if sequence % 2 else 1200)
            for udp, destination in peers:
                udp.sendto(data, destination)
                received, peer = udp.recvfrom(65535)
                assert received == data and peer[:2] == destination, (destination, sequence)
    return f'{sequence} verified UDP round trips per address family over {seconds}s'


def _tun_checks(args, directory):
    _require_admin('Wintun integration test requires an elevated process')
    interface = args.interface
    if not interface or not interface.isdigit():
        raise ValueError('--interface must be a physical interface index')
    # Numeric echo destinations must be outside the reserved Fake IP pools.
    targets = ('192.0.2.231', 'fd00:198:19:253::2')
    prefixes = (targets[0] + '/32', targets[1] + '/128')
    query = "@(Get-NetRoute -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -in @('" + "','".join(prefixes) + "') }).Count"
    assert powershell(query) == '0', 'test prefixes already routed'
    name = 'AstraTest' + str(os.getpid())
    checks = []
    with upstream(True) as server:
        config = base(server, free_port()) + f'''
[tun]
name="{name}"
address="198.18.253.1"
prefix=30
ipv6_address="fd00:198:18:253::1"
ipv6_prefix=126
mtu=1500
interface="{interface}"
routes={json.dumps(list(prefixes))}
'''
        core = Core(args, directory, config, 'tun')
        try:
            core.ready()
            subprocess.run([core.binary, '--runtime', str(core.control), 'tun', 'on'], check=True, timeout=60)
            assert powershell(query) == '2'
            checks.append('signed Wintun adapter creation and IPv4/IPv6 owned host routes')
            for host in targets:
                for n in (1, 4096, 65536, 1048576):
                    with socket.create_connection((host, 18081), timeout=10) as stream:
                        payload = bytes([n % 251]) * n
                        stream.sendall(payload)
                        assert exact(stream, n) == payload
                        stream.shutdown(socket.SHUT_WR)
                        assert stream.recv(1) == b''
                family = socket.AF_INET6 if ':' in host else socket.AF_INET
                with socket.socket(family, socket.SOCK_DGRAM) as udp:
                    udp.settimeout(5)
                    for n in (0, 1, 64, 1200, 1473, 4096, 32000):
                        data = bytes([n % 251]) * n
                        udp.sendto(data, (host, 18082))
                        try:
                            received, peer = udp.recvfrom(65535)
                        except TimeoutError as error:
                            raise TimeoutError(f'{host}: no UDP reply for {n} bytes') from error
                        assert received == data and peer[0] == host and peer[1] == 18082
                checks.append(f'{host}: native TCP 1..1MiB + EOF; UDP 0..32000 including fragments')
                print('PASS', checks[-1], flush=True)
            if args.soak_seconds:
                checks.append(_soak_udp(targets, args.soak_seconds))
                print('PASS', checks[-1], flush=True)
            with socket.create_connection((targets[0], 18081), timeout=5) as existing:
                existing.sendall(b'before-reload')
                assert exact(existing, 13) == b'before-reload'
                assert core.command('--reload').returncode == 0
                assert powershell(query) == '2'
                existing.sendall(b'after-reload')
                assert exact(existing, 12) == b'after-reload'
                core.config.write_text(config.replace('mtu=1500', 'mtu=1279'), encoding='utf-8')
                assert core.command('--reload').returncode != 0
                existing.sendall(b'rollback')
                assert exact(existing, 8) == b'rollback'
                core.config.write_text(config, encoding='utf-8')
            with socket.create_connection((targets[0], 18081), timeout=5) as stream:
                stream.sendall(b'reloaded')
                assert exact(stream, 8) == b'reloaded'
            checks.append('same-adapter reload preserves owned routes and existing TCP; invalid reload rolls back')
        finally:
            core.close()
        assert powershell(query) == '0', 'owned routes leaked'
        assert powershell(f"@(Get-NetAdapter -Name '{name}' -ErrorAction SilentlyContinue).Count") == '0', 'test adapter leaked'
        checks.append('stop removes owned routes and test adapter')
    return checks


def run_modes(args):
    args.bin_dir = args.bin_dir.resolve()
    directory = args.output_dir.resolve()
    _prepare_output_dir(directory, private=(args.mode == 'tun'))
    core_bin = args.bin_dir / executable('astra-core')
    report = {
        'mode': args.mode,
        'passed': False,
        'platform': platform.platform(),
        'program': str(core_bin),
        'program_sha256': _file_sha256(core_bin),
    }

    def execute(out):
        out['checks'] = (_system_proxy_checks if args.mode == 'system-proxy' else _tun_checks)(args, directory)

    _run_reported(directory, report, execute)


def _network_snapshot():
    # Compare stable settings, with resolver order preserved. Include DHCP vs static
    # so restoring the same effective addresses as manual entries cannot pass.
    return json.loads(powershell(r"""
$ErrorActionPreference='Stop'
$clients = @(Get-DnsClient)
$servers = @(Get-DnsClientServerAddress | Sort-Object InterfaceIndex, AddressFamily)
$dns = @(foreach ($a in (Get-NetAdapter -IncludeHidden | Sort-Object InterfaceGuid)) {
    $guid = ([guid]$a.InterfaceGuid).ToString('B')
    $services = 'HKLM:\SYSTEM\CurrentControlSet\Services'
    $v4 = Get-ItemProperty -LiteralPath "$services\Tcpip\Parameters\Interfaces\$guid" -ErrorAction SilentlyContinue
    $v6 = Get-ItemProperty -LiteralPath "$services\Tcpip6\Parameters\Interfaces\$guid" -ErrorAction SilentlyContinue
    $client = $clients | Where-Object InterfaceIndex -eq $a.ifIndex
    $adapterServers = @($servers | Where-Object InterfaceIndex -eq $a.ifIndex)
    [ordered]@{guid=$guid; name=$a.Name; index=$a.ifIndex;
        static_v4=[string]$v4.NameServer; static_v6=[string]$v6.NameServer;
        domain=[string]$v4.Domain; suffix=[string]$client.ConnectionSpecificSuffix;
        servers_v4=@(($adapterServers | Where-Object AddressFamily -eq 2).ServerAddresses | Where-Object {$_});
        servers_v6=@(($adapterServers | Where-Object AddressFamily -eq 23).ServerAddresses | Where-Object {$_})}
})
[ordered]@{dns=$dns; search=@((Get-DnsClientGlobalSetting).SuffixSearchList);
    routes=@(Get-NetRoute -PolicyStore ActiveStore | Sort-Object DestinationPrefix,ifIndex,NextHop,RouteMetric |
        Select-Object DestinationPrefix,ifIndex,NextHop,RouteMetric,InterfaceMetric,Protocol)} | ConvertTo-Json -Depth 5 -Compress
"""))


def _physical_egress():
    return powershell(r"""
$hw = @((Get-NetAdapter -Physical | Where-Object Status -eq 'Up').ifIndex)
Get-NetRoute -PolicyStore ActiveStore -DestinationPrefix '0.0.0.0/0' |
    Where-Object {$_.ifIndex -in $hw} | Sort-Object @{Expression={$_.RouteMetric+$_.InterfaceMetric}},ifIndex |
    Select-Object -First 1 -ExpandProperty InterfaceAlias
""")


def _global_tun_configs(name, port):
    core_text = f"""shutdown_timeout_secs=1
[[outbounds]]
kind="socks5"
tag="echo"
server="127.0.0.1:{port}"
[proxy_groups.selected]
members=["echo"]
[tun]
name="{name}"
address="198.18.253.1"
prefix=30
ipv6_address="fd00:198:18:253::1"
ipv6_prefix=126
auto_interface=true
auto_gateway=true
routes={json.dumps(list(GLOBAL_PREFIXES))}
[dns]
listen=["127.0.0.1:{free_port()}"]
fake_ip=true
fake_ip_range="{GLOBAL_POOL}"
fake_ip_filter=[]
system_takeover=true
route_system_dns=true
[dns.magic_dns]
enable=true
domain="{GLOBAL_SUFFIX}"
[experimental]
network_recovery=true
"""
    routing_text = """direct_local=false
default_action="block"
[[rules]]
kind="domain_suffix"
value="group.astra.test"
action="proxy:selected"
"""
    return core_text, routing_text


def _global_tun_probe(server):
    host = uuid.uuid4().hex + '.group.astra.test'
    port = 18081
    addresses = socket.getaddrinfo(host + '.', port, socket.AF_INET, socket.SOCK_STREAM)
    ip = addresses[0][4][0]
    if ipaddress.ip_address(ip) not in GLOBAL_POOL:
        raise RuntimeError(f'system resolver returned {ip} for {host}')
    payload = os.urandom(4096)
    with socket.create_connection((ip, port), timeout=10) as client:
        client.sendall(payload)
        if exact(client, len(payload)) != payload:
            raise RuntimeError('TCP echo mismatch')
    if (1, host, port) not in server.hits:
        raise RuntimeError(f'selected group did not receive the original domain {host}')
    return {'host': host, 'fake_ip': ip, 'bytes': len(payload)}


def _exercise_global_tun(args, wintun, root, report):
    _require_admin('global routing requires an elevated native Windows test session')
    name = 'AstraGlobal' + uuid.uuid4().hex[:8]
    before = report['before'] = _network_snapshot()
    # Keep the baseline available even if the test machine loses power or the
    # harness itself is terminated while DNS and routes are under test.
    (root / 'before.json').write_text(json.dumps(before, indent=2), encoding='utf-8')
    if any(r['DestinationPrefix'] in GLOBAL_PREFIXES for r in before['routes']):
        raise RuntimeError('existing split default routes conflict with the test')
    initial = _physical_egress()
    if not initial:
        raise RuntimeError('no active physical IPv4 default route')
    runtime = root / 'runtime'
    private_directory(runtime)
    with upstream(True) as server, _env_vars(ASTRA_RUNTIME_DIR=runtime, ASTRA_WINTUN_DLL=wintun):
        profile, routing_profile = _global_tun_configs(name, server.server_address[1])
        (root / 'global.routing.toml').write_text(routing_profile, encoding='utf-8')
        core = Core(args, root, profile, 'global')
        try:
            core.ready()
            subprocess.run([core.binary, '--runtime', str(core.control), 'tun', 'on'], check=True, timeout=90)
            live = report['active'] = _network_snapshot()
            nic = next(d for d in live['dns'] if d['name'] == name)
            routes = {r['DestinationPrefix'] for r in live['routes'] if r['ifIndex'] == nic['index']}
            if not set(GLOBAL_PREFIXES) <= routes or nic['suffix'] != GLOBAL_SUFFIX or '198.18.253.2' not in nic['servers_v4']:
                raise RuntimeError('active split defaults, DNS or search suffix differ')
            report['probes'] = [_global_tun_probe(server)]
            if args.case == 'switch':
                def changed():
                    current = _physical_egress()
                    files = list((runtime / 'egress').glob('*.cache'))
                    if current and current != initial and len(files) == 1:
                        if json.loads(files[0].read_bytes()).get('interface') == current:
                            return current
                print('Switch to another physical default interface now.', flush=True)
                report['switched_to'] = _wait_for(changed, args.switch_timeout, 'physical and core egress did not switch')
                report['probes'].append(_global_tun_probe(server))
                print('Restore the original physical network now.', flush=True)
                _wait_for(lambda: _physical_egress() == initial, args.switch_timeout, 'original default route did not return')
            if args.case == 'kill':
                if not list((runtime / 'network-recovery').glob('*.json')):
                    raise RuntimeError('missing crash recovery journal before termination')
                core.child.kill()
                core.child.wait(timeout=15)
        finally:
            try:
                core.close()
            finally:
                def restored():
                    report['after'] = _network_snapshot()
                    return report['after'] == before and not list((runtime / 'network-recovery').glob('*.json'))
                _wait_for(restored, 90, 'network settings did not return to the recorded baseline')


def run_global_tun(args):
    args.bin_dir = args.bin_dir.resolve()
    wintun = (args.wintun or (args.bin_dir / 'wintun.dll')).resolve()
    if not wintun.is_file():
        raise FileNotFoundError(f'Missing wintun.dll: {wintun}')
    output_dir = args.output_dir.resolve()
    output_dir.parent.mkdir(parents=True, exist_ok=True)
    private_directory(output_dir)
    report = {'case': args.case, 'passed': False, 'os': platform.platform()}

    def execute(out):
        core_bin = args.bin_dir / executable('astra-core')
        out['binaries'] = {p.name: _file_sha256(p) for p in (core_bin, wintun)}
        _exercise_global_tun(args, wintun, output_dir, out)

    _run_reported(output_dir, report, execute)


def _tun_reuse_checks(args, directory):
    _require_admin('TUN reuse test requires an elevated test process')
    dll = ctypes.WinDLL(str(args.bin_dir / 'wintun.dll'), use_last_error=True)
    dll.WintunCreateAdapter.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR, ctypes.c_void_p]
    dll.WintunCreateAdapter.restype = ctypes.c_void_p
    dll.WintunCloseAdapter.argtypes = [ctypes.c_void_p]
    dll.WintunStartSession.argtypes = [ctypes.c_void_p, wintypes.DWORD]
    dll.WintunStartSession.restype = ctypes.c_void_p
    dll.WintunEndSession.argtypes = [ctypes.c_void_p]
    name = f'AstraReuseTest{os.getpid()}'
    handle = dll.WintunCreateAdapter(name, 'Astra reuse regression', None)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    checks = []
    try:
        index = powershell(f"(Get-NetAdapter -Name '{name}').ifIndex")
        with upstream(True) as server:
            config = base(server, free_port()) + f'''
[tun]
name="{name}"
address="198.18.252.1"
prefix=30
ipv6_address="fd00:198:18:252::1"
ipv6_prefix=126
mtu=1500
routes=[]
'''
            core = Core(args, directory, config, 'reuse')
            try:
                core.ready()
                assert powershell(f"(Get-NetAdapter -Name '{name}').ifIndex") == index
                log = core.log_path.read_text(encoding='utf-8')
                assert 'Windows TUN session opened' in log and 'reused=true' in log, log
                assert powershell(f"@(Get-NetIPAddress -InterfaceIndex {index} -IPAddress '198.18.252.1').Count") == '1'
                assert powershell(f"@(Get-NetIPAddress -InterfaceIndex {index} -IPAddress 'fd00:198:18:252::1').Count") == '1'
                checks.append('reuse existing Wintun with unchanged interface index and configured IPv4/IPv6')
                assert core.command('--reload').returncode == 0
                checks.append('same-device reload reuses its active session')
                contender_config = base(server, free_port()) + '\n[tun]' + config.split('[tun]', 1)[1]
                contender_config = contender_config.replace('mtu=1500', 'mtu=1400').replace('198.18.252.1', '198.18.252.2')
                contender = Core(args, directory, contender_config, 'busy')
                try:
                    contender.child.wait(timeout=15)
                    assert contender.child.returncode != 0
                    log = contender.log_path.read_text(encoding='utf-8')
                    assert 'open existing Windows TUN' in log, log
                    assert powershell(f"(Get-NetIPInterface -InterfaceIndex {index} -AddressFamily IPv4).NlMtu") == '1500'
                    assert powershell(f"@(Get-NetIPAddress -InterfaceIndex {index} -IPAddress '198.18.252.1').Count") == '1'
                    checks.append('busy-session failure preserves active adapter address and MTU')
                finally:
                    contender.close()
            finally:
                core.close()
            assert powershell(f"(Get-NetAdapter -Name '{name}').ifIndex") == index
            session = dll.WintunStartSession(handle, 0x200000)
            if not session:
                raise ctypes.WinError(ctypes.get_last_error())
            dll.WintunEndSession(session)
            checks.append('stop releases the session and preserves the external adapter')
    finally:
        dll.WintunCloseAdapter(handle)
    deadline = time.monotonic() + 10
    while powershell(f"@(Get-NetAdapter -Name '{name}' -ErrorAction SilentlyContinue).Count") != '0':
        assert time.monotonic() < deadline, 'owned test adapter leaked'
        time.sleep(0.1)
    checks.append('external owner close removes only its test adapter')
    return checks


def run_tun_reuse(args):
    args.bin_dir = args.bin_dir.resolve()
    directory = args.output_dir.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    report = {'passed': False}
    _run_reported(directory, report, lambda out: out.__setitem__('checks', _tun_reuse_checks(args, directory)))


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        'subcommand',
        nargs='?',
        choices=('core', 'modes', 'global-tun', 'tun-reuse'),
        help='optional suite selector (default: core)',
    )
    selector = parser.add_mutually_exclusive_group()
    selector.add_argument('--suite', choices=('core', 'modes', 'global-tun', 'tun-reuse'), default=None,
                          help='explicit suite to run (default: core)')
    selector.add_argument('--modes', dest='suite', action='store_const', const='modes',
                          help='run WinINet system-proxy or Wintun host-route TUN integration')
    selector.add_argument('--global-tun', dest='suite', action='store_const', const='global-tun',
                          help='run global split-default TUN and Fake-IP DNS regression')
    selector.add_argument('--tun-reuse', dest='suite', action='store_const', const='tun-reuse',
                          help='run external Wintun adapter reuse and contention regression')
    parser.add_argument('--bin-dir', type=pathlib.Path, default=None,
                        help='directory containing Astra binaries (default: target debug output)')
    parser.add_argument('--output-dir', type=pathlib.Path, default=None,
                        help='artifact/evidence output directory (required for modes, global-tun, tun-reuse)')
    # --modes options
    parser.add_argument('--mode', choices=('system-proxy', 'tun'),
                        help='mode to verify when running --modes')
    parser.add_argument('--interface',
                        help='physical interface index for --modes --mode tun')
    parser.add_argument('--soak-seconds', type=int, default=0,
                        help='additional duration of UDP traffic per address family (--modes --mode tun)')
    parser.add_argument('--test-cert-dir', type=pathlib.Path,
                        help='existing temporary test certificate directory (--modes --mode system-proxy)')
    # --global-tun options
    parser.add_argument('--case', choices=('stop', 'kill', 'switch'),
                        help='scenario case when running --global-tun')
    parser.add_argument('--wintun', type=pathlib.Path, default=None,
                        help='path to signed wintun.dll (default: <bin-dir>/wintun.dll)')
    parser.add_argument('--switch-timeout', type=int, default=180,
                        help='egress switch timeout in seconds (--global-tun --case switch)')
    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.subcommand and args.suite:
        parser.error('specify at most one suite selector')
    suite = args.suite or args.subcommand or 'core'
    args.bin_dir = resolve_binary_dir(args.bin_dir, profile='debug')
    if suite in ('modes', 'global-tun', 'tun-reuse') and args.output_dir is None:
        parser.error(f'--output-dir is required for {suite}')
    if suite == 'modes':
        if not args.mode:
            parser.error('--mode is required for modes')
        if args.mode == 'tun' and (not args.interface or not args.interface.isdigit()):
            parser.error('--interface must be a physical interface index for --mode tun')
    if suite == 'global-tun' and not args.case:
        parser.error('--case is required for global-tun')
    runners = {
        'core': run_core,
        'modes': run_modes,
        'global-tun': run_global_tun,
        'tun-reuse': run_tun_reuse,
    }
    runners[suite](args)


if __name__ == '__main__':
    main()
