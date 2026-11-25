"""Shared benchmark utilities used by native_network_benchmark without importing CLI scripts."""
import contextlib
import hashlib
import json
import os
import statistics
import subprocess
import threading
import time

try:
    import psutil
except ImportError:
    psutil = None

from astra_tools.platform import interrupt, process_flags
from astra_tools.workspace import ROOT


def digest(path):
    value = hashlib.sha256()
    with path.open('rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def binary_hashes(directory):
    extension = '.exe' if os.name == 'nt' else ''
    return {name: digest(directory / (name + extension))
            for name in ('astra-core',)}


def save(path, value):
    temporary = path.with_suffix('.tmp')
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
    temporary.replace(path)


def rules_text(count):
    rows = ['[routing]\ndefault_action="direct"\ndirect_local=false\n']
    for index in range(count):
        kind, value = [
            ('domain_exact', f'host{index}.example.invalid'),
            ('domain_suffix', f'suffix{index}.example.invalid'),
            ('ip_cidr', f'198.18.{(index // 256) % 256}.{index % 256}/32'),
            ('port', str(1 + index % 1024)),
        ][index % 4]
        rows.append(f'[[routing.rules]]\nkind="{kind}"\nvalue="{value}"\naction="direct"\n')
    return ''.join(rows)


def trial_config(port, route_kind, max_connections, *, rules=0, decision_cache_ttl_secs=None):
    action = 'proxy:bench' if route_kind == 'group' else 'direct'
    lines = [
        f'socks5_listen = "127.0.0.1:{port}"',
        f'max_connections = {max_connections}',
        'shutdown_timeout_secs = 1',
    ]
    if decision_cache_ttl_secs is not None:
        lines.append(f'decision_cache_ttl_secs = {decision_cache_ttl_secs}')
    if route_kind == 'group':
        lines.append(
            '[proxy_groups.bench]\nmode = "select"\nmembers = ["DIRECT"]\n'
            'selected = "DIRECT"\ndisconnect_on_manual = true'
        )
    if rules:
        lines.append(rules_text(rules).rstrip())
    else:
        lines.append(f'[routing]\ndefault_action = "{action}"\ndirect_local = false')
    return '\n'.join(lines) + '\n'


@contextlib.contextmanager
def proxy_process(binary, config, directory):
    environment = dict(os.environ)
    for key in ('ASTRA_HOSTED', 'ASTRA_CONTROL_SOCKET'):
        environment.pop(key, None)
    environment['ASTRA_CONTROL_SOCKET'] = str(directory / 'control.sock')
    environment['RUST_LOG'] = 'warn'
    options = process_flags()
    if os.name == 'nt':
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        startup.wShowWindow = subprocess.SW_HIDE
        options['startupinfo'] = startup
    log_path = directory / 'core.log'
    with log_path.open('w', encoding='utf-8') as log:
        child = subprocess.Popen([str(binary), str(config)], cwd=ROOT, env=environment,
                                 stdin=subprocess.DEVNULL, stdout=log, stderr=log, **options)
        try:
            yield child, log_path
        finally:
            descendants = []
            if psutil is not None:
                with contextlib.suppress(psutil.Error):
                    descendants = psutil.Process(child.pid).children(recursive=True)
            if child.poll() is None:
                try:
                    interrupt(child)
                    child.wait(timeout=10)
                except (OSError, subprocess.TimeoutExpired):
                    child.kill()
                    child.wait(timeout=10)
            if descendants:
                _, remaining = psutil.wait_procs(descendants, timeout=3)
                for descendant in remaining:
                    with contextlib.suppress(psutil.Error):
                        descendant.kill()
                psutil.wait_procs(remaining, timeout=3)


class Resources:
    def __init__(self, *pids):
        self.roots = [psutil.Process(pid) for pid in pids] if psutil is not None else []
        self.cpu = {}
        self.peak_rss = 0
        self.current_rss = None
        self.peak_processes = 0
        self.errors = set()
        self.process_names = set()
        self.samples = 0
        self.per_process = {}
        self.lock = threading.Lock()

    def sample(self):
        with self.lock:
            return self._sample()

    def _sample(self):
        self.current_rss = None
        if not self.roots:
            return None
        try:
            processes = {process.pid: process for root in self.roots
                         for process in [root] + root.children(recursive=True)}.values()
        except psutil.Error as error:
            self.errors.add(type(error).__name__)
            return None
        total_rss = 0
        alive = 0
        for process in processes:
            try:
                identity = (process.pid, process.create_time())
                cpu = process.cpu_times()
                self.cpu[identity] = max(self.cpu.get(identity, 0), cpu.user + cpu.system)
                rss = process.memory_info().rss
                total_rss += rss
                record = self.per_process.setdefault(identity, {"pid": process.pid, "name": process.name(), "sampled_peak_rss_bytes": 0, "sampled_cpu_seconds": 0})
                record["sampled_peak_rss_bytes"] = max(record["sampled_peak_rss_bytes"], rss)
                record["sampled_cpu_seconds"] = max(record["sampled_cpu_seconds"], cpu.user + cpu.system)
                self.process_names.add(process.name())
                alive += 1
            except psutil.Error as error:
                self.errors.add(type(error).__name__)
        self.current_rss = total_rss
        self.samples += 1
        self.peak_rss = max(self.peak_rss, total_rss)
        self.peak_processes = max(self.peak_processes, alive)
        return sum(self.cpu.values())

    def result(self, start_cpu, end_cpu, elapsed):
        with self.lock:
            available = start_cpu is not None and end_cpu is not None and not self.errors
            seconds = max(0, end_cpu - start_cpu) if available else None
            return {
                'collector': 'psutil core process tree' if self.roots else 'unavailable (install psutil)',
                'cpu_seconds_during_throughput': round(seconds, 6) if seconds is not None else None,
                'cpu_percent_one_core_100': round(seconds / elapsed * 100, 2) if seconds is not None else None,
                'sampled_peak_aggregate_rss_bytes': self.peak_rss if self.samples else None,
                'peak_process_count': self.peak_processes if self.samples else None,
                'process_names': sorted(self.process_names),
                'per_process': list(self.per_process.values()),
                'sample_interval_ms': 100,
                'samples': self.samples,
                'collection_errors': sorted(self.errors),
            }


def aggregate(trials):
    grouped = {}
    for trial in trials:
        for key, row in trial['scenarios'].items():
            grouped.setdefault(key, {'before': [], 'after': []})[trial['side']].append(row)
    scenarios, flags = {}, []
    for key, sides in sorted(grouped.items()):
        metrics = {}
        names = sorted({name for rows in sides.values() for row in rows for name in row['metrics']})
        for name in names:
            values = {side: [row['metrics'].get(name) for row in rows] for side, rows in sides.items()}
            valid = {side: [value for value in data if value is not None] for side, data in values.items()}
            medians = {side: statistics.median(data) if data else None for side, data in valid.items()}
            before, after = medians['before'], medians['after']
            change = ((after / before - 1) * 100
                      if before is not None and before > 0 and after is not None else None)
            metrics[name] = {**medians, 'change_percent': change,
                             'valid_samples': {side: len(data) for side, data in valid.items()},
                             'samples': values}
            if change is None:
                continue
            regressed = ((name.startswith('throughput_') and after < before * .97)
                         or (name.endswith(('_p95_ms', '_p99_ms')) and after > before * 1.05))
            if regressed:
                flags.append({'scenario': key, 'metric': name, 'change_percent': change})
        scenarios[key] = {
            'rounds': {side: len(rows) for side, rows in sides.items()},
            'metrics': metrics,
            'resource_issues': {side: sorted({issue for row in rows for issue in row['resource_issues']})
                                for side, rows in sides.items()},
        }
    return {'scenarios': scenarios, 'regressions': flags}
