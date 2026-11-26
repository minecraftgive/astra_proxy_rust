#!/usr/bin/env python3
"""Hot switch/reload: existing TCP survives, new traffic switches, invalid candidates roll back."""
import argparse
import contextlib
import os
import pathlib
import signal
import socket
import subprocess
import tempfile
import threading
import time

from astra_tools.fixtures.meter import Meter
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

    with tempfile.TemporaryDirectory(prefix='astra-reload-') as td, contextlib.ExitStack() as stack:
        d = pathlib.Path(td)
        echo = stack.enter_context(EchoServer(('127.0.0.1', 0), Echo))
        threading.Thread(target=echo.serve_forever, daemon=True).start()
        stack.callback(echo.shutdown)
        destination = echo.server_address[1]
        peer_port = free_port()
        peer_cfg = d / 'peer.toml'
        peer_cfg.write_text(
            f'socks5_listen="127.0.0.1:{peer_port}"\n'
            'shutdown_timeout_secs=1\n',
            encoding='utf-8',
        )
        peer_cfg.with_suffix('.routing.toml').write_text(
            'direct_local=false\n'
            'default_action="direct"\n',
            encoding='utf-8',
        )
        peer_control = d / 'peer.ctl'
        peer_env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(peer_control))
        peer_stop = StopPolicy(mode='control', timeout=10, command=(str(core_bin), '--stop', str(peer_control)))
        peer, log = stack.enter_context(process([str(core_bin), str(peer_cfg)], d, 'peer', env=peer_env, stop=peer_stop))
        wait_port(peer_port, peer, log)
        wait_socket(peer_control, peer, log)
        meters = []
        for _ in range(2):
            meter = stack.enter_context(EchoServer(('127.0.0.1', 0), Meter))
            meter.destination = peer_port
            meter.connections = 0
            meter.lock = threading.Lock()
            threading.Thread(target=meter.serve_forever, daemon=True).start()
            stack.callback(meter.shutdown)
            meters.append(meter)
        sp = free_port()
        config = d / 'core.toml'
        control = d / 'core-control.sock'

        def write_pair(target, selected='a', port=sp, watch=False):
            target.write_text(f'''socks5_listen="127.0.0.1:{port}"
watch_config={str(watch).lower()}
shutdown_timeout_secs=1
[[outbounds]]
kind="socks5"
tag="a"
server="127.0.0.1:{meters[0].server_address[1]}"
[[outbounds]]
kind="socks5"
tag="b"
server="127.0.0.1:{meters[1].server_address[1]}"
''', encoding='utf-8')
            target.with_name(f'{target.stem}.routing.toml').write_text(
                f'direct_local=false\ndefault_action="proxy:{selected}"\n',
                encoding='utf-8',
            )

        def reload(path=None, ok=True, sock=control):
            command = [str(core_bin), '--switch' if path else '--reload', str(sock)] + ([str(path)] if path else [])
            result = subprocess.run(command, capture_output=True, text=True, timeout=10)
            assert (result.returncode == 0) == ok, result.stdout + result.stderr

        def probe(port=sp, expected=0):
            client, status = socks(port, destination)
            with client:
                assert status == expected, (status, expected)
                if status == 0:
                    client.sendall(b'echo')
                    assert exact(client, 4) == b'echo'

        env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(control))
        stop_policy = StopPolicy(mode='control', timeout=10, command=(str(core_bin), '--stop', str(control)))
        write_pair(config)
        with process([str(core_bin), str(config)], d, 'core-routed', env=env, stop=stop_policy) as (app, log):
            wait_port(sp, app, log)
            wait_socket(control, app, log)
            old, status = socks(sp, destination)
            assert status == 0
            with old:
                old.sendall(b'old1')
                assert exact(old, 4) == b'old1'
                replacement = d / 'selected-b.toml'
                write_pair(replacement, 'b')
                reload(path=replacement)
                probe()
                assert meters[1].connections == 1
                old.sendall(b'old2')
                assert exact(old, 4) == b'old2'
                replacement.write_text('invalid=[', encoding='utf-8')
                reload(ok=False)
                probe()
                blocked = socket.socket()
                blocked.bind(('127.0.0.1', 0))
                blocked.listen()
                with blocked:
                    write_pair(replacement, 'a', blocked.getsockname()[1])
                    reload(ok=False)
                    probe()
                # A successful switch keeps the switched file as its active path.
                if hasattr(signal, 'SIGHUP'):
                    write_pair(replacement, 'a')
                    app.send_signal(signal.SIGHUP)
                    for _ in range(50):
                        count = meters[0].connections
                        probe()
                        if meters[0].connections > count:
                            break
                        time.sleep(.02)
                    else:
                        raise AssertionError('SIGHUP did not reload switched path')
                write_pair(replacement, 'a', watch=True)
                reload()
                write_pair(replacement, 'b', watch=True)
                time.sleep(1.2)
                count = meters[1].connections
                probe()
                assert meters[1].connections == count + 1
                new_port = free_port()
                write_pair(replacement, 'b', new_port)
                reload()
                probe(new_port)
                with contextlib.suppress(ConnectionRefusedError):
                    socket.create_connection(('127.0.0.1', sp), timeout=5).close()
                    raise AssertionError('old listener still accepting')
                write_pair(replacement, 'b', new_port)
                replacement.write_text(replacement.read_text(encoding='utf-8').replace('socks5_listen', 'http_listen'), encoding='utf-8')
                reload()
                with socket.create_connection(('127.0.0.1', new_port), timeout=3) as http:
                    http.sendall(f'CONNECT 127.0.0.1:{destination} HTTP/1.1\r\n\r\n'.encode())
                    header = b''
                    while not header.endswith(b'\r\n\r\n'):
                        header += exact(http, 1)
                    assert header.startswith(b'HTTP/1.1 200')
                    http.sendall(b'role')
                    assert exact(http, 4) == b'role'
                old.sendall(b'old3')
                assert exact(old, 4) == b'old3'
            print('PASS core reload: switch path/node/listener, SIGHUP, file watch, parse/bind rollback, old TCP retained', flush=True)
        assert not control.exists()

        # Exercise companion .routing.toml reload/switch/rollback and 600s decision-cache invalidation.
        def core_doc(watch=False, port=sp):
            return (
                f'socks5_listen="127.0.0.1:{port}"\n'
                f'watch_config={str(watch).lower()}\n'
                'decision_cache_ttl_secs=600\n'
                'shutdown_timeout_secs=1\n'
            )

        def routing_doc(action='direct'):
            return (
                'direct_local=false\n'
                f'default_action="{action}"\n'
            )

        def write_rules_pair(target, action='direct', watch=False, port=sp):
            target.write_text(core_doc(watch=watch, port=port), encoding='utf-8')
            target.with_suffix('.routing.toml').write_text(routing_doc(action), encoding='utf-8')

        config_routing = config.with_suffix('.routing.toml')
        write_rules_pair(config)
        with process([str(core_bin), str(config)], d, 'core-rules', env=env, stop=stop_policy) as (app, log):
            wait_port(sp, app, log)
            wait_socket(control, app, log)
            old, status = socks(sp, destination)
            assert status == 0
            with old:
                probe()
                config_routing.write_text(routing_doc('block'), encoding='utf-8')
                reload()
                probe(expected=2)
                old.sendall(b'alive')
                assert exact(old, 5) == b'alive'
                config_routing.write_text('broken=[', encoding='utf-8')
                reload(ok=False)
                probe(expected=2)
                config_routing.write_text(routing_doc('block'), encoding='utf-8')
                config.write_text('broken=[', encoding='utf-8')
                reload(ok=False)
                probe(expected=2)
                config.write_text(core_doc(), encoding='utf-8')
                next_file = d / 'next-rules.toml'
                write_rules_pair(next_file, 'direct', watch=True)
                reload(path=next_file)
                probe()
                next_file.with_suffix('.routing.toml').write_text(routing_doc('block'), encoding='utf-8')
                time.sleep(1.2)
                probe(expected=2)
            print('PASS routing core: companion .routing.toml reload, 600s cache invalidated, switch/watch, rollback, old TCP retained', flush=True)
        assert not control.exists()


if __name__ == '__main__':
    main()
