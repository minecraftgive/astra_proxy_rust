#!/usr/bin/env python3
"""Real local process rules and LAN fallback, without changing system networking."""
import argparse
import contextlib
import http.server
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

from astra_tools.net import UdpEcho, UdpEchoServer, free_port, socks_connect, udp_probe
from astra_tools.platform import executable, process_flags
from astra_tools.processes import wait_port, wait_socket


class Server(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Length', '2')
        self.end_headers()
        self.wfile.write(b'ok')

    def log_message(self, *args):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=Path, required=True)
    args = parser.parse_args()
    binaries = args.bin_dir.resolve()
    curl = shutil.which('curl.exe' if os.name == 'nt' else 'curl')
    assert curl, 'curl is required for a second application identity'
    with tempfile.TemporaryDirectory(prefix='astra-process-') as temporary, contextlib.ExitStack() as stack:
        root = Path(temporary)
        server = stack.enter_context(http.server.ThreadingHTTPServer(('127.0.0.1', 0), Server))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        port = server.server_address[1]
        udp = stack.enter_context(UdpEchoServer(('127.0.0.1', 0), UdpEcho))
        threading.Thread(target=udp.serve_forever, daemon=True).start()
        stack.callback(udp.shutdown)
        socks, http_port = free_port(), free_port()
        config = root / 'core.toml'
        routing_config = root / 'core.routing.toml'

        def write_config(kind='process_name', value=None, direct=True):
            if value is None:
                value = Path(sys.executable).name
            config.write_text(
                f'socks5_listen="127.0.0.1:{socks}"\n'
                f'http_listen="127.0.0.1:{http_port}"\n'
                'shutdown_timeout_secs=1\n',
                encoding='utf-8',
            )
            routing_config.write_text(
                'default_action="block"\n'
                f'direct_local={str(direct).lower()}\n'
                '[[rules]]\n'
                f'kind={json.dumps(kind)}\n'
                f'value={json.dumps(value)}\n'
                'action="block"\n',
                encoding='utf-8',
            )

        write_config()
        core_log = root / 'astra-core.log'
        endpoint = root / 'astra-core.ctl'
        binary = str(binaries / executable('astra-core'))
        log = stack.enter_context(core_log.open('w', encoding='utf-8'))
        child = subprocess.Popen([binary, str(config)], stdout=log, stderr=subprocess.STDOUT,
                                 env=dict(os.environ, ASTRA_CONTROL_SOCKET=str(endpoint), ASTRA_LOG_LEVEL='route'), **process_flags())

        def cleanup():
            if child.poll() is None:
                stop = subprocess.run([binary, '--stop', str(endpoint)], capture_output=True, timeout=10)
                if stop.returncode:
                    child.kill()
            child.wait(timeout=15)

        stack.callback(cleanup)
        wait_socket(endpoint, child, core_log, timeout=10)
        wait_port(socks, child, core_log)

        def python_blocked():
            client, status = socks_connect(socks, '127.0.0.1', port)
            client.close()
            assert status == 2, (status, core_log.read_text(encoding='utf-8'))
            for verb in [f'GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n', f'CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n']:
                with socket.create_connection(('127.0.0.1', http_port), timeout=5) as client:
                    client.sendall(verb.encode())
                    assert b' 403 ' in client.recv(4096).split(b'\r\n', 1)[0]

        def curl_allowed(socks_mode=False):
            option = ['--socks5-hostname', f'127.0.0.1:{socks}'] if socks_mode else ['--proxy', f'http://127.0.0.1:{http_port}']
            result = subprocess.run([curl, '--silent', '--show-error', '--fail', '--max-time', '5', '--noproxy', '', *option, f'http://127.0.0.1:{port}/'], capture_output=True, timeout=10)
            assert result.returncode == 0 and result.stdout == b'ok', (result, core_log.read_text(encoding='utf-8'))

        # Alternating applications share a destination and cache generation.
        for _ in range(2):
            python_blocked()
            curl_allowed()
            curl_allowed(True)
        try:
            udp_probe(socks, udp.server_address[1], sizes=[17], hosts=['127.0.0.1'])
        except (TimeoutError, socket.timeout):
            pass
        else:
            raise AssertionError('Process-blocked UDP unexpectedly reached its destination')

        def reload():
            subprocess.run([binary, '--reload', str(endpoint)], check=True, capture_output=True, timeout=10)
            time.sleep(.2)

        write_config('process_path', str(Path(sys.executable).resolve()))
        reload()
        python_blocked()
        curl_allowed()
        write_config('process_name', 'no-such-application-for-test')
        reload()
        udp_probe(socks, udp.server_address[1], sizes=[0, 17], hosts=['127.0.0.1'])
        # Disabling the fallback restores the configured default BLOCK for curl.
        write_config('process_path', str(Path(sys.executable).resolve()), False)
        reload()
        result = subprocess.run([curl, '--silent', '--fail', '--max-time', '5', '--noproxy', '', '--proxy', f'http://127.0.0.1:{http_port}', f'http://127.0.0.1:{port}/'], capture_output=True, timeout=10)
        assert result.returncode == 22
        text = core_log.read_text(encoding='utf-8')
        assert 'process=Some(ProcessInfo' in text
        assert Path(sys.executable).name.lower() in text.lower()
    print('PASS process name/path, SOCKS/HTTP/CONNECT/UDP attribution, cross-application cache isolation, local DIRECT fallback, reload and opt-out')


if __name__ == '__main__':
    main()
