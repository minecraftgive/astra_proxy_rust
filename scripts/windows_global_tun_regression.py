"""Exercise global Windows routing and restore on a dedicated native test machine."""
import argparse
import ctypes
import hashlib
import ipaddress
import json
import os
import platform
import socket
import subprocess
import time
import uuid
from pathlib import Path
from unittest.mock import patch

from astra_tools.net import exact, free_port
from astra_tools.processes import running_core, wait_socket
from astra_tools.windows import Core, powershell, private_directory, upstream

PREFIXES = ("0.0.0.0/1", "128.0.0.0/1", "::/1", "8000::/1")
POOL = ipaddress.ip_network("198.19.0.0/16")
SUFFIX = "suffix.astra.test"


def snapshot():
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


def physical_egress():
    return powershell(r"""
$hw = @((Get-NetAdapter -Physical | Where-Object Status -eq 'Up').ifIndex)
Get-NetRoute -PolicyStore ActiveStore -DestinationPrefix '0.0.0.0/0' |
    Where-Object {$_.ifIndex -in $hw} | Sort-Object @{Expression={$_.RouteMetric+$_.InterfaceMetric}},ifIndex |
    Select-Object -First 1 -ExpandProperty InterfaceAlias
""")


def wait_for(check, timeout, message):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(1)
    raise RuntimeError(message)


def configs(root, name, port):
    endpoint = json.dumps((root / "rule.sock").as_posix())
    rules = f"""socket={endpoint}
direct_local=false
default_action="block"
[[rules]]
kind="domain_suffix"
value="group.astra.test"
action="proxy:selected"
"""
    proxy = f"""rule_socket={endpoint}
shutdown_timeout_secs=1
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
routes={json.dumps(PREFIXES)}
[dns]
listen=["127.0.0.1:{free_port()}"]
fake_ip=true
fake_ip_range="{POOL}"
fake_ip_filter=[]
system_takeover=true
route_system_dns=true
[dns.magic_dns]
enable=true
domain="{SUFFIX}"
[experimental]
network_recovery=true
"""
    return rules, proxy


def probe(server):
    host = uuid.uuid4().hex + ".group.astra.test"
    port = 18081
    addresses = socket.getaddrinfo(host + ".", port, socket.AF_INET, socket.SOCK_STREAM)
    ip = addresses[0][4][0]
    if ipaddress.ip_address(ip) not in POOL:
        raise RuntimeError(f"system resolver returned {ip} for {host}")
    payload = os.urandom(4096)
    with socket.create_connection((ip, port), timeout=10) as client:
        client.sendall(payload)
        if exact(client, len(payload)) != payload:
            raise RuntimeError("TCP echo mismatch")
    if (1, host, port) not in server.hits:
        raise RuntimeError(f"selected group did not receive the original domain {host}")
    return {"host": host, "fake_ip": ip, "bytes": len(payload)}


def exercise(args, report):
    if not ctypes.windll.shell32.IsUserAnAdmin():
        raise PermissionError("global routing requires an elevated native Windows test session")
    root = args.output_dir
    name = "AstraGlobal" + uuid.uuid4().hex[:8]
    before = report["before"] = snapshot()
    # Keep the baseline available even if the test machine loses power or the
    # harness itself is terminated while DNS and routes are under test.
    (root / "before.json").write_text(json.dumps(before, indent=2), encoding="utf-8")
    if any(r["DestinationPrefix"] in PREFIXES for r in before["routes"]):
        raise RuntimeError("existing split default routes conflict with the test")
    initial = physical_egress()
    if not initial:
        raise RuntimeError("no active physical IPv4 default route")
    runtime = root / "runtime"
    private_directory(runtime)
    with upstream(True) as server, patch.dict(os.environ, ASTRA_RUNTIME_DIR=str(runtime), ASTRA_WINTUN_DLL=str(args.wintun)):
        rules, profile = configs(root, name, server.server_address[1])
        rule_file = root / "rule.toml"
        rule_file.write_text(rules, encoding="utf-8")
        with running_core(args.bin_dir / "astra-rule.exe", rule_file, root / "rule.ctl", root) as (rule, log, _):
            wait_socket(root / "rule.ctl", rule, log, timeout=30)
            core = Core(args, root, profile, "global")
            try:
                core.ready()
                subprocess.run([core.binary, "--runtime", core.control, "tun", "on"], check=True, timeout=90)
                live = report["active"] = snapshot()
                nic = next(d for d in live["dns"] if d["name"] == name)
                routes = {r["DestinationPrefix"] for r in live["routes"] if r["ifIndex"] == nic["index"]}
                if not set(PREFIXES) <= routes or nic["suffix"] != SUFFIX or "198.18.253.2" not in nic["servers_v4"]:
                    raise RuntimeError("active split defaults, DNS or search suffix differ")
                report["probes"] = [probe(server)]
                if args.case == "switch":
                    def changed():
                        current = physical_egress()
                        files = list((runtime / "egress").glob("*.cache"))
                        if current and current != initial and len(files) == 1:
                            if json.loads(files[0].read_bytes()).get("interface") == current:
                                return current
                    print("Switch to another physical default interface now.", flush=True)
                    report["switched_to"] = wait_for(changed, args.switch_timeout, "physical and core egress did not switch")
                    report["probes"].append(probe(server))
                    print("Restore the original physical network now.", flush=True)
                    wait_for(lambda: physical_egress() == initial, args.switch_timeout, "original default route did not return")
                if args.case == "kill":
                    if not list((runtime / "network-recovery").glob("*.json")):
                        raise RuntimeError("missing crash recovery journal before termination")
                    core.child.kill()
                    core.child.wait(timeout=15)
            finally:
                try:
                    core.close()
                finally:
                    def restored():
                        report["after"] = snapshot()
                        return report["after"] == before and not list((runtime / "network-recovery").glob("*.json"))
                    wait_for(restored, 90, "network settings did not return to the recorded baseline")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=("stop", "kill", "switch"), required=True)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--wintun", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--switch-timeout", type=int, default=180)
    args = parser.parse_args()
    for key in ("bin_dir", "wintun", "output_dir"):
        setattr(args, key, getattr(args, key).resolve())
    args.output_dir.parent.mkdir(parents=True, exist_ok=True)
    private_directory(args.output_dir)
    report = {"case": args.case, "passed": False, "os": platform.platform()}
    try:
        report["binaries"] = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                              for p in (args.bin_dir / "astra-proxy.exe", args.bin_dir / "astra-rule.exe", args.wintun)}
        exercise(args, report)
        report["passed"] = True
    except Exception as error:
        report["error"] = repr(error)
        raise
    finally:
        (args.output_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()

