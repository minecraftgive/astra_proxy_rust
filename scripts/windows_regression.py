#!/usr/bin/env python3
"""Native local regression: IPC, TCP/UDP, reload, single-core and graceful exit."""
import argparse
import contextlib
import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

from astra_tools.net import Echo, EchoServer, UdpEcho, UdpEchoServer, exact, free_port, socks_connect, udp_probe
from astra_tools.platform import executable, interrupt, process_flags
from astra_tools.processes import wait_port
from astra_tools.workspace import ROOT, resolve_binary_dir


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=pathlib.Path, default=None)
    args = parser.parse_args()
    args.bin_dir = resolve_binary_dir(args.bin_dir, profile='debug')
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
                child = subprocess.Popen([binary, str(config)], stdout=log, stderr=subprocess.STDOUT,
                                         env=dict(os.environ, ASTRA_CONTROL_SOCKET=str(control)), **process_flags())
                try:
                    deadline = time.monotonic() + 15
                    while not control.exists():
                        if child.poll() is not None or time.monotonic() > deadline:
                            raise RuntimeError(log_path.read_text(encoding='utf-8'))
                        time.sleep(.03)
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
            isolated.write_text(f'socks5_listen="127.0.0.1:{port}"\nshutdown_timeout_secs=1\n[[outbounds]]\nkind="socks5"\ntag="upstream"\nserver="127.0.0.1:{sp}"\n', encoding='utf-8')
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


if __name__ == '__main__':
    main()
