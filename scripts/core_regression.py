#!/usr/bin/env python3
"""Black-box regressions for admission, reload, and clean shutdown on astra-core."""
import argparse
import os
import pathlib
import socket
import subprocess
import tempfile
import threading

from astra_tools.net import Echo, EchoServer, exact, free_port, socks
from astra_tools.platform import executable
from astra_tools.processes import StopPolicy, process, wait_port, wait_socket
from astra_tools.workspace import resolve_binary_dir


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=pathlib.Path, default=None)
    parser.add_argument('--debug', action='store_true')
    args = parser.parse_args()
    args.bin_dir = resolve_binary_dir(args.bin_dir, profile='debug' if args.debug else 'release')
    binaries = args.bin_dir.resolve()
    core_bin = binaries / executable('astra-core')

    with tempfile.TemporaryDirectory(prefix='astra-regression-') as td, EchoServer(('127.0.0.1', 0), Echo) as echo:
        directory = pathlib.Path(td)
        threading.Thread(target=echo.serve_forever, daemon=True).start()
        destination = echo.server_address[1]
        sp, hp = free_port(), free_port()
        core_path = directory / 'core.toml'
        routing_path = directory / 'core.routing.toml'
        control_path = directory / 'core.ctl'

        def write_core(*, max_connections, default_action='direct'):
            core_path.write_text(
                f'socks5_listen="127.0.0.1:{sp}"\n'
                f'http_listen="127.0.0.1:{hp}"\n'
                f'max_connections={max_connections}\n'
                'decision_cache_ttl_secs=0\n'
                'shutdown_timeout_secs=1\n',
                encoding='utf-8',
            )
            routing_path.write_text(
                'direct_local=false\n'
                f'default_action="{default_action}"\n',
                encoding='utf-8',
            )

        write_core(max_connections=1, default_action='direct')
        with process([str(core_bin), str(core_path)], directory, 'core-single') as (core, core_log):
            wait_port(hp, core, core_log)
            # An idle SOCKS listener must not reserve the only session permit.
            with socket.create_connection(('127.0.0.1', hp), timeout=3) as client:
                client.sendall(f'CONNECT 127.0.0.1:{destination} HTTP/1.1\r\n\r\n'.encode())
                assert client.recv(1024).startswith(b'HTTP/1.1 200')
                client.sendall(b'http')
                assert exact(client, 4) == b'http'
            client, status = socks(sp, destination)
            with client:
                assert status == 0
                client.sendall(b'socks')
                assert exact(client, 5) == b'socks'
            print('PASS max_connections=1: both idle-listener paths', flush=True)

        # Restart with capacity for an established stream plus reload/block probes.
        write_core(max_connections=8, default_action='direct')
        env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(control_path))
        stop_policy = StopPolicy(mode='control', timeout=10, command=(str(core_bin), '--stop', str(control_path)))
        with process([str(core_bin), str(core_path)], directory, 'core-reload', env=env, stop=stop_policy) as (core, log):
            wait_port(sp, core, log)
            wait_socket(control_path, core, log)
            existing, status = socks(sp, destination)
            with existing:
                assert status == 0
                existing.sendall(b'alive')
                assert exact(existing, 5) == b'alive'
                write_core(max_connections=8, default_action='block')
                subprocess.run([str(core_bin), '--reload', str(control_path)], check=True, timeout=10)
                denied, status = socks(sp, destination)
                denied.close()
                assert status == 2, status
                existing.sendall(b'still-alive')
                assert exact(existing, 11) == b'still-alive'
        assert not control_path.exists(), 'graceful shutdown left stale control endpoint'

        with process([str(core_bin), str(core_path)], directory, 'core-restart', env=env, stop=stop_policy) as (core, log):
            wait_port(sp, core, log)
            wait_socket(control_path, core, log)
            denied, status = socks(sp, destination)
            denied.close()
            assert status == 2, status
        assert not control_path.exists(), 'restart graceful shutdown left stale control endpoint'
        print('PASS core reload/restart: companion .routing.toml enforced, established TCP survives, graceful shutdown cleans endpoint', flush=True)
        echo.shutdown()


if __name__ == '__main__':
    main()
