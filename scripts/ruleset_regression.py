#!/usr/bin/env python3
"""Mihomo -> native rule providers, MMDB, updates and failed-update retention."""
import argparse
import contextlib
import functools
import http.server
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time

from astra_tools.fixtures.rules import geoip, geosite, mmdb
from astra_tools.net import Echo, EchoServer, exact, free_port, socks_connect
from astra_tools.platform import executable, process_flags
from astra_tools.processes import wait_port, wait_socket
from astra_tools.workspace import resolve_binary_dir


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=Path, default=None)
    parser.add_argument('--debug', action='store_true')
    args = parser.parse_args()
    binaries = resolve_binary_dir(args.bin_dir, profile='debug' if args.debug else 'release').resolve()
    core_bin = str(binaries / executable('astra-core'))
    convert_bin = str(binaries / executable('astra-convert'))
    state = {'payload': b'DST-PORT,1\n', 'requests': 0}

    class Provider(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            state['requests'] += 1
            body = state['geosite'] if self.path == '/geosite' else state['geoip'] if self.path == '/geoip' else state['payload']
            self.send_response(200)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    with tempfile.TemporaryDirectory(prefix='astra-sources-') as temporary, contextlib.ExitStack() as stack:
        root = Path(temporary)
        runtime = root / 'runtime'
        env = dict(os.environ, ASTRA_RUNTIME_DIR=str(runtime))
        run = functools.partial(subprocess.run, env=env)

        def cached_resource(payload):
            matches = [path for path in (runtime / 'resources').glob('*.cache')
                       if path.read_bytes() == payload]
            assert len(matches) == 1, ('expected one runtime resource cache', matches)
            return matches[0]

        source = root / 'source'
        source.mkdir()
        output = root / 'converted'
        echo = stack.enter_context(EchoServer(('127.0.0.1', 0), Echo))
        provider_server = stack.enter_context(http.server.ThreadingHTTPServer(('127.0.0.1', 0), Provider))
        for server in [echo, provider_server]:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            stack.callback(server.shutdown)
        port = echo.server_address[1]
        socks = free_port()
        state['payload'] = f'DST-PORT,{port}\n'.encode()
        local = source / 'local.txt'
        local.write_text('127.0.0.1/32\n', encoding='utf-8')
        database = source / 'Country.mmdb'
        mmdb(database)
        yaml = source / 'mihomo.yaml'
        yaml.write_text(f'''socks-port: {socks}
rule-providers:
  domains:
    type: inline
    behavior: domain
    payload: ['+.blocked.test']
  local:
    type: file
    behavior: ipcidr
    format: text
    path: local.txt
  remote:
    type: http
    behavior: classical
    format: text
    url: http://127.0.0.1:{provider_server.server_address[1]}/rules
    interval: 1
rules:
  - RULE-SET,domains,REJECT
  - RULE-SET,remote,REJECT
  - RULE-SET,local,DIRECT,no-resolve
  - GEOIP,CN,REJECT,no-resolve
  - MATCH,REJECT
''', encoding='utf-8')
        run([convert_bin, str(yaml), '--include-config', '--strict', '-o', str(output)], check=True, capture_output=True, timeout=10)
        assert state['requests'] == 0, 'converter must remain offline'
        core_cfg = output / 'core.toml'
        core_cfg.write_text('watch_config=true\nshutdown_timeout_secs=1\n' + core_cfg.read_text(encoding='utf-8'), encoding='utf-8')
        control = root / 'astra-core.ctl'
        log = root / 'astra-core.log'
        output_log = stack.enter_context(log.open('w', encoding='utf-8'))
        child = subprocess.Popen([core_bin, str(core_cfg)], stdout=output_log, stderr=subprocess.STDOUT,
                                 env=dict(env, ASTRA_CONTROL_SOCKET=str(control)), **process_flags())

        def cleanup():
            if child.poll() is None:
                result = run([core_bin, '--stop', str(control)], capture_output=True, timeout=10)
                if result.returncode:
                    child.kill()
            child.wait(timeout=15)

        stack.callback(cleanup)
        wait_socket(control, child, log, timeout=10)
        wait_port(socks, child, log)

        def status(host='127.0.0.1'):
            client, result = socks_connect(socks, host, port)
            with client:
                if result == 0:
                    client.sendall(b'echo')
                    assert exact(client, 4) == b'echo'
            return result

        def until(expected, host='127.0.0.1'):
            deadline = time.monotonic() + 8
            while True:
                result = status(host)
                if result == expected:
                    return
                assert time.monotonic() < deadline, (expected, result, log.read_text(encoding='utf-8'))
                time.sleep(.1)

        def write_core_pair(path, routing_body):
            path.write_text(f'socks5_listen="127.0.0.1:{socks}"\nshutdown_timeout_secs=1\n', encoding='utf-8')
            path.with_suffix('.routing.toml').write_text(routing_body, encoding='utf-8')

        assert status('a.blocked.test') == 2
        assert status() == 2, 'remote provider must block before local allow'
        state['payload'] = b'DOMAIN,unused.test\n'
        until(0)
        cache = cached_resource(state['payload'])
        assert not (output / 'rule-cache').exists(), 'remote cache must stay outside configuration directory'
        cached = cache.read_bytes()
        requests = state['requests']
        state['payload'] = b'SRC-PORT,80\n'
        deadline = time.monotonic() + 5
        while state['requests'] == requests:
            assert time.monotonic() < deadline
            time.sleep(.1)
        time.sleep(.1)
        assert status() == 0 and cache.read_bytes() == cached, 'invalid remote update replaced valid content'
        requests = state['requests']
        state['payload'] = b'DOMAIN-REGEX,[\n'
        deadline = time.monotonic() + 5
        while state['requests'] == requests:
            assert time.monotonic() < deadline
            time.sleep(.1)
        time.sleep(.1)
        assert status() == 0 and cache.read_bytes() == cached, 'invalid regular expression replaced valid provider cache'
        local.write_text('192.0.2.0/24\n', encoding='utf-8')
        until(2)
        local.write_text('invalid-cidr\n', encoding='utf-8')
        time.sleep(1.3)
        assert status() == 2, 'failed local update changed active rules'
        local.write_text('127.0.0.1/32\n', encoding='utf-8')
        until(0)
        alternate = root / 'geoip.toml'
        write_core_pair(alternate, f'default_action="direct"\ngeoip_database={json.dumps(database.as_posix())}\n[[rules]]\nkind="geoip"\nvalue="CN"\naction="block"\n')
        run([core_bin, '--switch', str(control), str(alternate)], check=True, capture_output=True, timeout=10)
        until(2)
        database.write_bytes(b'invalid-mmdb')
        result = run([core_bin, '--reload', str(control)], capture_output=True, timeout=10)
        assert result.returncode != 0 and status() == 2, 'invalid MMDB reload changed active rules'
        mmdb(database)
        ip_source = source / 'geoip.dat'
        geoip(ip_source)
        state['geoip'] = ip_source.read_bytes()
        ip_yaml = source / 'ip.yaml'
        ip_yaml.write_text(f"socks-port: {socks}\ngeodata-mode: true\ngeox-url: {{geoip: 'http://127.0.0.1:{provider_server.server_address[1]}/geoip'}}\nrule-providers: {{ips: {{type: inline, behavior: classical, payload: ['GEOIP,telegram,no-resolve']}}}}\nrules: ['RULE-SET,ips,REJECT,no-resolve','MATCH,DIRECT']\n", encoding='utf-8')
        ip_output = root / 'ip-converted'
        before = state['requests']
        run([convert_bin, str(ip_yaml), '--include-config', '--strict', '-o', str(ip_output)], check=True, capture_output=True, timeout=10)
        assert state['requests'] == before, 'GeoIP conversion must remain offline'
        ip_config = ip_output / 'core.toml'
        ip_config.write_text('shutdown_timeout_secs=1\n' + ip_config.read_text(encoding='utf-8'), encoding='utf-8')
        ip_routing = ip_output / 'core.routing.toml'
        ip_routing.write_text('geoip_interval = 1\n' + ip_routing.read_text(encoding='utf-8'), encoding='utf-8')
        result = run([core_bin, '--switch', str(control), str(ip_config)], capture_output=True, timeout=10)
        assert result.returncode == 0, result.stderr.decode(errors='replace')
        until(2)
        ip_cache = cached_resource(state['geoip'])
        cached_ip = ip_cache.read_bytes()
        geoip(ip_source, category='missing')
        state['geoip'] = ip_source.read_bytes()
        time.sleep(1.3)
        assert status() == 2 and ip_cache.read_bytes() == cached_ip, 'missing GeoIP category replaced cache'
        state['geoip'] = b'invalid-geoip-dat'
        time.sleep(1.3)
        assert status() == 2 and ip_cache.read_bytes() == cached_ip, 'invalid GeoIP update replaced cache'
        geoip(ip_source, networks=('192.0.2.0/24',))
        state['geoip'] = ip_source.read_bytes()
        until(0)
        # A failed explicit local switch keeps the currently applied generation.
        broken_ip = root / 'missing-category.toml'
        write_core_pair(broken_ip, f'default_action="direct"\ngeoip_database={json.dumps(ip_source.as_posix())}\n[[rules]]\nkind="geoip"\nvalue="missing"\naction="block"\n')
        result = run([core_bin, '--switch', str(control), str(broken_ip)], capture_output=True, timeout=10)
        assert result.returncode != 0 and status() == 0
        site_source = source / 'geosite.dat'
        geosite(site_source, include_localhost=True)
        state['geosite'] = site_source.read_bytes()
        site_config = root / 'geosite.toml'

        def select_site(selector):
            write_core_pair(site_config, f'default_action="direct"\ngeosite_database="site-cache.dat"\ngeosite_url="http://127.0.0.1:{provider_server.server_address[1]}/geosite"\ngeosite_interval=1\n[[rules]]\nkind="geosite"\nvalue="{selector}"\naction="block"\n')
            result = run([core_bin, '--switch', str(control), str(site_config)], capture_output=True, timeout=10)
            assert result.returncode == 0, result.stderr.decode(errors='replace')

        select_site('TEST')
        assert status('localhost') == 2
        for host in ['exact.test', 'suffix.test', 'rx42.test', 'a.keyword.test']:
            assert status(host) == 2
        select_site('test@cn')
        until(0, 'localhost')
        assert status('suffix.test') == 2
        select_site('test@!cn')
        until(2, 'localhost')
        site_cache = cached_resource(state['geosite'])
        cached_site = site_cache.read_bytes()
        state['geosite'] = cached_site.replace(b'TEST', b'NONE')
        time.sleep(1.3)
        assert status('localhost') == 2 and site_cache.read_bytes() == cached_site
        state['geosite'] = b'invalid-database'
        time.sleep(1.3)
        assert status('localhost') == 2 and site_cache.read_bytes() == cached_site
        # Check the converter's local-database override and classical GEOSITE provider.
        site_yaml = source / 'site.yaml'
        site_yaml.write_text(f"socks-port: {socks}\nrule-providers: {{sites: {{type: inline, behavior: classical, payload: ['GEOSITE,test@!cn']}}}}\nrules: ['RULE-SET,sites,REJECT','MATCH,DIRECT']\n", encoding='utf-8')
        site_output = root / 'site-converted'
        run([convert_bin, str(site_yaml), '--include-config', '--strict', '--geosite-db', str(site_source), '-o', str(site_output)], check=True, capture_output=True, timeout=10)
        result = run([core_bin, '--switch', str(control), str(site_output / 'core.toml')], capture_output=True, timeout=10)
        assert result.returncode == 0, result.stderr.decode(errors='replace')
        assert status('localhost') == 2
        provider_server.shutdown()
        provider_server.server_close()
        result = run([core_bin, '--check', str(core_cfg)], capture_output=True, timeout=20)
        assert result.returncode == 0, result.stderr.decode(errors='replace')
        core_routing = output / 'core.routing.toml'
        missing = output / 'missing-cache.toml'
        missing.write_text(core_cfg.read_text(encoding='utf-8'), encoding='utf-8')
        missing_text, replacements = re.subn(r'rule-cache/provider-\d+\.[a-z]+', 'rule-cache/missing.text', core_routing.read_text(encoding='utf-8'))
        assert replacements == 1, 'expected one remote provider cache reference'
        missing.with_suffix('.routing.toml').write_text(missing_text, encoding='utf-8')
        # Unavailable resources retain the existing warn-and-skip behavior; invalid
        # content is rejected above. Check in an isolated runtime without a cache.
        empty_runtime = root / 'empty-runtime'
        result = run([core_bin, '--check', str(missing)], capture_output=True, timeout=20, env=dict(env, ASTRA_RUNTIME_DIR=str(empty_runtime)))
        warning = result.stdout + result.stderr
        assert result.returncode == 0, warning.decode(errors='replace')
        assert b'rule-set unavailable' in warning and b'skipping dependent rules' in warning, warning
        assert not list((empty_runtime / 'resources').glob('*.cache')), 'unavailable provider unexpectedly produced a cache'
        # The missing provider must leave the inline/local rules and explicit
        # default action intact, rather than replacing the whole engine.
        result = run([core_bin, '--switch', str(control), str(missing)], capture_output=True, timeout=20)
        assert result.returncode == 0, result.stderr.decode(errors='replace')
        until(0)
        assert status('a.blocked.test') == 2
        assert status('127.0.0.2') == 2
        assert cache.read_bytes() == cached
    print('PASS offline conversion, inline/file/HTTP providers, reference order, live updates, invalid-download cache retention, MMDB/GeoIP DAT/GEOSITE lookup, missing-category rejection, failed reload retention, offline cached startup, unavailable-provider warning and preserved inline/local/default decisions')


if __name__ == '__main__':
    main()
