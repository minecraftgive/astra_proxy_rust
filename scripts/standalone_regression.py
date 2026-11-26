#!/usr/bin/env python3
"""Standalone TCP/HTTP/UDP mode and [routing] requirement validation on single-process astra-core."""
import argparse
import contextlib
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import threading

from astra_tools.fixtures.meter import Meter
from astra_tools.net import Echo, EchoServer, UdpEcho, UdpEchoServer, exact, free_port, socks, udp_probe
from astra_tools.platform import executable
from astra_tools.processes import StopPolicy, process, wait_port, wait_socket
from astra_tools.workspace import ROOT, resolve_binary_dir


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=pathlib.Path, default=None)
    parser.add_argument('--debug', action='store_true')
    args = parser.parse_args()
    args.bin_dir = resolve_binary_dir(args.bin_dir, profile='debug' if args.debug else 'release')
    binaries = args.bin_dir.resolve()
    core_bin = binaries / executable('astra-core')

    with tempfile.TemporaryDirectory(prefix='astra-standalone-') as td, contextlib.ExitStack() as stack:
        d = pathlib.Path(td)
        peer_port = free_port()
        peer_cfg = d / 'peer.toml'
        peer_cfg.write_text(
            f'socks5_listen="127.0.0.1:{peer_port}"\n'
            'shutdown_timeout_secs=1\n',
            encoding='utf-8',
        )
        (d / 'peer.routing.toml').write_text(
            'direct_local=false\n'
            'default_action="direct"\n',
            encoding='utf-8',
        )
        peer_control = d / 'peer.ctl'
        peer_env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(peer_control))
        peer_stop = StopPolicy(mode='control', timeout=10, command=(str(core_bin), '--stop', str(peer_control)))
        peer, peer_log = stack.enter_context(process([str(core_bin), str(peer_cfg)], d, 'peer', env=peer_env, stop=peer_stop))
        wait_port(peer_port, peer, peer_log)
        wait_socket(peer_control, peer, peer_log)
        meter = stack.enter_context(EchoServer(('127.0.0.1', 0), Meter))
        meter.destination = peer_port
        meter.connections = 0
        meter.lock = threading.Lock()
        echo = stack.enter_context(EchoServer(('127.0.0.1', 0), Echo))
        udp = stack.enter_context(UdpEchoServer(('127.0.0.1', 0), UdpEcho))
        for listener in (meter, echo, udp):
            threading.Thread(target=listener.serve_forever, daemon=True).start()
            stack.callback(listener.shutdown)

        # A config with standalone = false (omitted) and no <stem>.routing.toml must fail --check.
        missing_routing = d / 'missing-routing.toml'
        missing_routing.write_text(
            f'socks5_listen="127.0.0.1:{free_port()}"\n'
            '[[outbounds]]\nkind="socks5"\ntag="selected"\n'
            f'server="127.0.0.1:{meter.server_address[1]}"\n',
            encoding='utf-8',
        )
        rejected = subprocess.run([str(core_bin), '--check', str(missing_routing)], capture_output=True, text=True, timeout=10)
        assert rejected.returncode != 0, 'config missing both <stem>.routing.toml and standalone=true unexpectedly passed --check'
        assert 'routing' in rejected.stderr.lower() or 'standalone' in rejected.stderr.lower(), rejected.stderr

        # A core.toml containing inline [routing] must ALSO fail --check.
        inline_routing = d / 'inline-routing.toml'
        inline_routing.write_text(
            f'socks5_listen="127.0.0.1:{free_port()}"\n'
            '[routing]\n'
            'default_action="direct"\n',
            encoding='utf-8',
        )
        (d / 'inline-routing.routing.toml').write_text('default_action="direct"\n', encoding='utf-8')
        rejected_inline = subprocess.run([str(core_bin), '--check', str(inline_routing)], capture_output=True, text=True, timeout=10)
        assert rejected_inline.returncode != 0, 'core.toml containing inline [routing] unexpectedly passed --check'
        assert 'routing' in rejected_inline.stderr.lower() or 'unknown field' in rejected_inline.stderr.lower(), rejected_inline.stderr

        # Standalone mode with multiple outbounds requires standalone_outbound.
        ambiguous = d / 'ambiguous-standalone.toml'
        ambiguous.write_text(
            f'standalone=true\nsocks5_listen="127.0.0.1:{free_port()}"\n'
            f'[[outbounds]]\nkind="socks5"\ntag="a"\nserver="127.0.0.1:{meter.server_address[1]}"\n'
            '[[outbounds]]\nkind="socks5"\ntag="b"\nserver="127.0.0.1:1"\n',
            encoding='utf-8',
        )
        assert subprocess.run([str(core_bin), '--check', str(ambiguous)], capture_output=True, timeout=10).returncode != 0

        # Launcher must work with only astra-core present.
        only_core = d / 'bin'
        only_core.mkdir()
        shutil.copy2(core_bin, only_core / executable('astra-core'))
        for multiple in (False, True):
            sp, hp = free_port(), free_port()
            config = d / 'core.toml'
            config.write_text(
                f'''standalone=true
socks5_listen="127.0.0.1:{sp}"
http_listen="127.0.0.1:{hp}"
shutdown_timeout_secs=1
''' + ('standalone_outbound="selected"\n' if multiple else '') + f'''
[[outbounds]]
kind="socks5"
tag="selected"
server="127.0.0.1:{meter.server_address[1]}"
''' + ('''[[outbounds]]
kind="socks5"
tag="do-not-select"
server="127.0.0.1:1"
''' if multiple else ''),
                encoding='utf-8',
            )
            launcher = [sys.executable, str(ROOT / 'scripts/astra.py'), '--bin-dir', str(only_core), '--config', str(config)]
            subprocess.run(launcher + ['--check'], check=True, stdout=subprocess.DEVNULL)
            before = meter.connections
            with process(launcher, d, f'core-{multiple}') as (app, log):
                wait_port(sp, app, log)
                client, status = socks(sp, echo.server_address[1])
                with client:
                    assert status == 0, status
                    client.sendall(b'standalone-socks')
                    assert exact(client, 16) == b'standalone-socks'
                with socket.create_connection(('127.0.0.1', hp), timeout=3) as client:
                    client.sendall(f'CONNECT 127.0.0.1:{echo.server_address[1]} HTTP/1.1\r\n\r\n'.encode())
                    header = b''
                    while not header.endswith(b'\r\n\r\n'):
                        header += exact(client, 1)
                    assert header.startswith(b'HTTP/1.1 200')
                    client.sendall(b'http')
                    assert exact(client, 4) == b'http'
                udp_probe(sp, udp.server_address[1], sizes=(1, 1200, 4096), hosts=('127.0.0.1',))
                assert meter.connections - before == 3, 'traffic did not use upstream for both TCP listeners and UDP'
            print('PASS standalone ' + ('explicit node among multiple' if multiple else 'single node') + ': SOCKS/HTTP/UDP, upstream verified without [routing]', flush=True)

        # A broken upstream must fail closed even though the local target is reachable.
        sp = free_port()
        config = d / 'core.toml'
        config.write_text(
            f'standalone=true\nsocks5_listen="127.0.0.1:{sp}"\nshutdown_timeout_secs=1\n'
            f'[[outbounds]]\nkind="socks5"\ntag="offline"\nserver="127.0.0.1:{free_port()}"\n',
            encoding='utf-8',
        )
        with process([str(core_bin), str(config)], d, 'offline') as (app, log):
            wait_port(sp, app, log)
            client, status = socks(sp, echo.server_address[1])
            client.close()
            assert status == 5, status
        print('PASS standalone upstream outage fails closed (no direct fallback)', flush=True)


if __name__ == '__main__':
    main()
