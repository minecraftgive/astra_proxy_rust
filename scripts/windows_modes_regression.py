#!/usr/bin/env python3
"""Real WinINet and Wintun integration tests; restore owned system state on exit."""
from astra_tools.workspace import resolve_binary_dir
import argparse
from astra_tools.windows import WIN, Value, Option, Options, proxy_state, wininet_get, SocksHandler, SocksServer, upstream, Origin, Core, base, powershell
import contextlib
import ctypes as C
from ctypes import wintypes as W
import http.server
import hashlib
import json
import os
import pathlib
import platform
import socket
import socketserver
import ssl
import subprocess
import threading
import time
import traceback
from urllib.parse import urlsplit
from astra_tools.platform import process_flags
from astra_tools.net import exact, free_port

ROOT = pathlib.Path(__file__).resolve().parents[1]
























def system_proxy(args, directory):
    original = proxy_state()
    checks = []
    with upstream(False) as server, http.server.ThreadingHTTPServer(('127.0.0.1', 0), Origin) as origin:
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        port, http_port = free_port(), free_port()
        config = base(server, port).replace('shutdown_timeout_secs=1', f'http_listen="127.0.0.1:{http_port}"\nshutdown_timeout_secs=1')+'\n[system_proxy]\n'
        core = Core(args, directory, config, 'system-proxy')
        try:
            core.ready()
            active = proxy_state()
            assert active['flags'] == 3 and active['server'] == f'127.0.0.1:{http_port}', active
            assert not active['pac'] and core.journal.exists()
            body = wininet_get(f'http://system-proxy.astra.invalid:{origin.server_port}/wininet')
            assert body == b'astra-system-proxy:/wininet'+bytes(range(256))*256
            assert (1, 'system-proxy.astra.invalid', origin.server_port) in server.hits
            checks.append('actual WinINet PRECONFIG HTTP, 64 KiB streaming, takeover settings')
            certs = args.test_cert_dir.resolve() if args.test_cert_dir else directory/'tls'
            if not certs.exists():
                subprocess.run([str(args.bin_dir/'astra-server-core.exe'),'--generate-cert',str(certs),'localhost'],check=True,capture_output=True,timeout=10)
            with http.server.ThreadingHTTPServer(('127.0.0.1',0),Origin) as secure:
                context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                context.load_cert_chain(certs/'cert.pem',certs/'key.pem')
                secure.socket = context.wrap_socket(secure.socket,server_side=True)
                threading.Thread(target=secure.serve_forever,daemon=True).start()
                try:
                    body = wininet_get(f'https://system-proxy.astra.invalid:{secure.server_port}/https')
                    assert body == b'astra-system-proxy:/https'+bytes(range(256))*256
                    assert (1,'system-proxy.astra.invalid',secure.server_port) in server.hits
                finally:
                    secure.shutdown()
            checks.append('actual WinINet PRECONFIG HTTPS through CONNECT, 64 KiB TLS transfer')
            # Dedicated CONNECT tunnel traverses the same selected upstream.
            with socket.create_connection(('127.0.0.1', http_port), timeout=5) as stream:
                stream.sendall(f'CONNECT system-proxy.astra.invalid:{origin.server_port} HTTP/1.1\r\nHost: system-proxy.astra.invalid\r\n\r\n'.encode())
                response = bytearray()
                while not response.endswith(b'\r\n\r\n'):
                    response.extend(exact(stream, 1))
                assert response.startswith(b'HTTP/1.1 200'), response
                stream.sendall(b'GET /connect HTTP/1.0\r\nHost: test\r\n\r\n')
                assert b'200 OK' in stream.recv(1024)
            checks.append('CONNECT tunnel')
            contender = Core(args, directory, config.replace(str(port), str(free_port()), 1).replace(f':{http_port}', f':{free_port()}'), 'system-proxy-contender')
            try:
                assert contender.child.wait(timeout=15) != 0
                assert proxy_state() == active
            finally:
                contender.close()
            checks.append('exclusive takeover ownership')
            core.config.write_text(config.replace('[system_proxy]',''),encoding='utf-8')
            assert core.command('--reload').returncode == 0
            assert proxy_state() == original and not core.journal.exists()
            core.config.write_text(config,encoding='utf-8')
            assert core.command('--reload').returncode == 0
            assert proxy_state() == active
            checks.append('hot reload disables/restores and re-enables takeover')
        finally:
            core.close()
            origin.shutdown()
        assert proxy_state() == original and not core.journal.exists(), 'normal shutdown did not restore settings'
        checks.append('normal shutdown restores original proxy/PAC/bypass/flags')
        # Crash recovery is an experimental opt-in; the default keeps no record.
        core = Core(args, directory, config+'\n[experimental]\nnetwork_recovery=true\n', 'system-proxy-crash')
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




def soak_udp(targets, seconds):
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


def tun(args, directory):
    if not C.windll.shell32.IsUserAnAdmin():
        raise PermissionError('Wintun integration test requires an elevated process')
    interface = args.interface
    if not interface or not interface.isdigit():
        raise ValueError('--interface must be a physical interface index')
    # Numeric echo destinations must be outside the reserved Fake IP pools.
    targets = ('192.0.2.231', 'fd00:198:19:253::2')
    prefixes = (targets[0]+'/32', targets[1]+'/128')
    query = "@(Get-NetRoute -ErrorAction SilentlyContinue | Where-Object { $_.DestinationPrefix -in @('"+"','".join(prefixes)+"') }).Count"
    assert powershell(query) == '0', 'test prefixes already routed'
    name = 'AstraTest'+str(os.getpid())
    checks = []
    with upstream(True) as server:
        config = base(server, free_port())+f'''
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
                        payload = bytes([n % 251])*n
                        stream.sendall(payload)
                        assert exact(stream,n) == payload
                        stream.shutdown(socket.SHUT_WR)
                        assert stream.recv(1) == b''
                family = socket.AF_INET6 if ':' in host else socket.AF_INET
                with socket.socket(family, socket.SOCK_DGRAM) as udp:
                    udp.settimeout(5)
                    for n in (0, 1, 64, 1200, 1473, 4096, 32000):
                        data = bytes([n % 251])*n
                        udp.sendto(data, (host, 18082))
                        try:
                            received, peer = udp.recvfrom(65535)
                        except TimeoutError as error:
                            raise TimeoutError(f'{host}: no UDP reply for {n} bytes') from error
                        assert received == data and peer[0] == host and peer[1] == 18082
                checks.append(f'{host}: native TCP 1..1MiB + EOF; UDP 0..32000 including fragments')
                print('PASS',checks[-1],flush=True)
            if args.soak_seconds:
                checks.append(soak_udp(targets, args.soak_seconds))
                print('PASS', checks[-1], flush=True)
            with socket.create_connection((targets[0], 18081), timeout=5) as existing:
                existing.sendall(b'before-reload')
                assert exact(existing,13) == b'before-reload'
                assert core.command('--reload').returncode == 0
                assert powershell(query) == '2'
                existing.sendall(b'after-reload')
                assert exact(existing,12) == b'after-reload'
                core.config.write_text(config.replace('mtu=1500','mtu=1279'),encoding='utf-8')
                assert core.command('--reload').returncode != 0
                existing.sendall(b'rollback')
                assert exact(existing,8) == b'rollback'
                core.config.write_text(config,encoding='utf-8')
            with socket.create_connection((targets[0], 18081), timeout=5) as stream:
                stream.sendall(b'reloaded')
                assert exact(stream,8) == b'reloaded'
            checks.append('same-adapter reload preserves owned routes and existing TCP; invalid reload rolls back')
        finally:
            core.close()
        assert powershell(query) == '0', 'owned routes leaked'
        assert powershell(f"@(Get-NetAdapter -Name '{name}' -ErrorAction SilentlyContinue).Count") == '0', 'test adapter leaked'
        checks.append('stop removes owned routes and test adapter')
    return checks


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--mode', choices=['system-proxy','tun'], required=True)
    parser.add_argument('--bin-dir', type=pathlib.Path, default=None)
    parser.add_argument('--output-dir', type=pathlib.Path, required=True)
    parser.add_argument('--interface')
    parser.add_argument('--soak-seconds', type=int, default=0, help='additional duration of UDP traffic per address family')
    parser.add_argument('--test-cert-dir', type=pathlib.Path, help='existing temporary test certificate directory; avoids invoking a certificate generator')
    args = parser.parse_args(); args.bin_dir = resolve_binary_dir(args.bin_dir, profile='debug')
    args.bin_dir = args.bin_dir.resolve()
    directory = args.output_dir.resolve()
    if args.mode == 'tun' and not directory.exists() and C.windll.shell32.IsUserAnAdmin():
        from astra_tools.windows import private_directory
        directory.parent.mkdir(parents=True, exist_ok=True)
        private_directory(directory)
    else:
        directory.mkdir(parents=True, exist_ok=True)
    report = {'mode':args.mode, 'passed':False, 'platform':platform.platform(),
              'program':str(args.bin_dir/'astra-proxy.exe'),
              'program_sha256':hashlib.sha256((args.bin_dir/'astra-proxy.exe').read_bytes()).hexdigest()}
    try:
        report['checks'] = (system_proxy if args.mode == 'system-proxy' else tun)(args,directory)
        report['passed'] = True
        print(json.dumps(report,indent=2),flush=True)
    except Exception:
        report['error'] = traceback.format_exc()
        raise
    finally:
        (directory/'result.json').write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')


if __name__ == '__main__':
    main()
