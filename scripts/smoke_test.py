#!/usr/bin/env python3
"""Process-level smoke test for single-process astra-core.
Build first: cargo build --release.
"""
import pathlib
import subprocess
import tempfile

from astra_tools.net import Echo, EchoServer as ThreadedServer, exact as recv_exact, free_port, socks_connect
from astra_tools.platform import executable, interrupt, process_flags
from astra_tools.processes import wait_port as wait_for_tcp
from astra_tools.workspace import ROOT, resolve_binary_dir


def main():
    BIN = resolve_binary_dir()
    core_bin = BIN / executable('astra-core')
    if not core_bin.exists():
        raise SystemExit('missing release executable; run cargo build --release first')
    socks, http = free_port(), free_port()
    with ThreadedServer(('127.0.0.1', 0), Echo) as echo, tempfile.TemporaryDirectory() as td:
        echo_port = echo.server_address[1]
        echo_thread = __import__('threading').Thread(target=echo.serve_forever, daemon=True)
        echo_thread.start()
        cfg_core = pathlib.Path(td) / 'core.toml'
        cfg_core.write_text(f'''socks5_listen = "127.0.0.1:{socks}"
http_listen = "127.0.0.1:{http}"
''', encoding='utf-8')
        cfg_core.with_suffix('.routing.toml').write_text('''default_action = "direct"
[[rules]]
kind = "domain_exact"
value = "blocked.test"
action = "block"
''', encoding='utf-8')
        proc = subprocess.Popen([str(core_bin), str(cfg_core)], cwd=ROOT, **process_flags())
        try:
            wait_for_tcp(socks, proc)
            wait_for_tcp(http, proc)

            # SOCKS5 -> Direct -> local echo
            conn, reply = socks_connect(socks, '127.0.0.1', echo_port)
            assert reply == 0, f'expected direct success, got {reply}'
            with conn:
                conn.sendall(b'astra-hello')
                assert recv_exact(conn, 11) == b'astra-hello'
            conn, reply = socks_connect(socks, 'blocked.test', 443)
            assert reply == 2, f'expected blocked, got {reply}'
            conn.close()

            # HTTP CONNECT -> Direct -> local echo
            import socket
            with socket.create_connection(('127.0.0.1', http), timeout=5) as conn:
                conn.sendall(f'CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: localhost\r\n\r\n'.encode())
                assert conn.recv(256).startswith(b'HTTP/1.1 200')
                conn.sendall(b'http-hello')
                assert recv_exact(conn, 10) == b'http-hello'
            with socket.create_connection(('127.0.0.1', http), timeout=5) as conn:
                conn.sendall(b'CONNECT blocked.test:443 HTTP/1.1\r\nHost: blocked.test\r\n\r\n')
                assert conn.recv(256).startswith(b'HTTP/1.1 403')
            print('PASS: SOCKS5 direct/block, HTTP CONNECT direct/block, single-process astra-core')
        finally:
            if proc.poll() is None:
                interrupt(proc)
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            echo.shutdown()


if __name__ == '__main__':
    main()
