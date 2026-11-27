"""Native exit/recovery acceptance in a disposable Windows VM. See docs/ERROR_RECOVERY.md."""
import argparse
import contextlib
import ctypes
import ipaddress
import json
import os
from pathlib import Path
import re
import subprocess
import time
import uuid

from astra_tools.net import free_port
from astra_tools.windows import Option, Options, WIN, powershell, private_directory, proxy_state


CAPTURE = "198.51.100.43/32"
BYPASS = "203.0.113.71/32"
DNS = "198.18.252.2"
SUFFIX = "audit.astra.invalid"
EXTERNAL_SUFFIX = "external.astra.invalid"
CASES = ("off-stop", "on-stop", "kill", "double-kill", "partial-kill", "compete", "proxy-conflict")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait_until(check, message, interval=.1, timeout=45):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(interval)
    raise RuntimeError(message)


def dns_state(guid):
    import winreg
    path = rf"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{{{guid}}}"
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, path) as key:
        def value(name):
            try:
                return winreg.QueryValueEx(key, name)[0]
            except FileNotFoundError:
                return ""
        return {"servers": re.findall(r"[^,;\s]+", value("NameServer")), "suffix": value("Domain")}


def snapshot(guid):
    result = json.loads(powershell(r"""
$ErrorActionPreference='Stop'
$adapters = @(Get-NetAdapter -IncludeHidden | Sort-Object ifIndex)
$adapter = @($adapters | Where-Object { ([guid]$_.InterfaceGuid) -eq [guid]'ADAPTER_GUID' })
if ($adapter.Count -ne 1) { throw 'Original adapter GUID missing or ambiguous' }
$i = $adapter[0].ifIndex
[ordered]@{
    name = $adapter[0].Name; index = $i
    interfaces = @($adapters | Select-Object Name,ifIndex,InterfaceGuid)
    effective_servers = @((Get-DnsClientServerAddress -InterfaceIndex $i -AddressFamily IPv4).ServerAddresses)
    effective_suffix = [string](Get-DnsClient -InterfaceIndex $i).ConnectionSpecificSuffix
    dns_markers = @(Get-ChildItem -LiteralPath ([Environment]::GetFolderPath('CommonApplicationData')) -Filter 'astra-dns-*.lock' |
        Sort-Object Name | ForEach-Object Name)
    addresses = @(Get-NetIPAddress -InterfaceIndex $i | Sort-Object IPAddress | Select-Object IPAddress,PrefixLength)
    parameters = @(Get-NetIPInterface -InterfaceIndex $i | Sort-Object AddressFamily | Select-Object AddressFamily,NlMtu,InterfaceMetric,AutomaticMetric)
    routes = @(Get-NetRoute -PolicyStore ActiveStore | Sort-Object DestinationPrefix,ifIndex,NextHop,RouteMetric |
        Select-Object DestinationPrefix,ifIndex,NextHop,RouteMetric,Protocol)
} | ConvertTo-Json -Depth 4 -Compress
""".replace("ADAPTER_GUID", str(guid))))
    result.update(dns=dns_state(guid), proxy=proxy_state())
    return result


def set_bypass(value):
    buffer = ctypes.create_unicode_buffer(value)
    option = Option(key=3)
    option.value.text = ctypes.cast(buffer, ctypes.c_void_p)
    options = Options(ctypes.sizeof(Options), None, 1, 0, ctypes.pointer(option))
    for key, data, size in [(75, ctypes.byref(options), ctypes.sizeof(options)), (39, None, 0), (37, None, 0)]:
        if not WIN.InternetSetOptionW(None, key, data, size):
            raise ctypes.WinError(ctypes.get_last_error())


def set_test_suffix(guid, suffix):
    subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference='Stop'; $a=@(Get-NetAdapter -IncludeHidden | Where-Object "
                    "{([guid]$_.InterfaceGuid) -eq [guid]$env:ASTRA_TEST_GUID}); "
                    "if($a.Count -ne 1 -or $a[0].Name -notlike 'AstraRecoveryTest*'){throw 'unexpected adapter'}; "
                    "if($env:ASTRA_TEST_SUFFIX){Set-DnsClient -InterfaceIndex $a[0].ifIndex "
                    "-ConnectionSpecificSuffix $env:ASTRA_TEST_SUFFIX}else{Set-DnsClient -InterfaceIndex "
                    "$a[0].ifIndex -ResetConnectionSpecificSuffix}"],
                   env=dict(os.environ, ASTRA_TEST_GUID=str(guid), ASTRA_TEST_SUFFIX=suffix), check=True, timeout=20)


class Core:
    def __init__(self, args, name, config, runtime):
        self.binary = args.binary
        self.control = args.output_dir / (name + ".ctl")
        profile = self.control.with_suffix(".toml")
        profile.write_text(config, encoding="utf-8")
        profile.with_name(name + ".routing.toml").write_text('default_action="proxy:direct"\n', encoding="utf-8")
        self.env = dict(os.environ, ASTRA_RUNTIME_DIR=str(runtime), ASTRA_CONTROL_SOCKET=str(self.control),
                        ASTRA_WINTUN_DLL=str(args.wintun))
        with self.control.with_suffix(".log").open("wb") as log:
            self.child = subprocess.Popen([self.binary, profile], env=self.env, cwd=args.output_dir,
                                          stdout=log, stderr=subprocess.STDOUT)

    def cli(self, *args, check=True):
        return subprocess.run([self.binary, *args], env=self.env, capture_output=True, text=True,
                              timeout=60, check=check)

    def toggle(self, resource, check=True):
        return self.cli("--runtime", self.control, resource, "on", check=check)

    def ready(self):
        def probe():
            require(self.child.poll() is None, f"core exited before ready: {self.control}")
            return self.control.exists() and self.cli("--runtime", self.control, "snapshot", check=False).returncode == 0
        wait_until(probe, "core readiness timeout")

    def stop(self):
        self.cli("--stop", self.control)
        return self.child.wait(60)

    def cleanup(self):
        if self.child.poll() is None:
            try:
                self.stop()
            finally:
                if self.child.poll() is None:
                    self.child.kill()
                    self.child.wait(10)


def exercise(args, report):
    import _winapi
    import psutil
    case, root, guid = args.case, args.output_dir, args.adapter_guid
    base = snapshot(guid)
    report["before"] = base
    require(base["name"].startswith("AstraRecoveryTest"), "use a dedicated AstraRecoveryTest* Wintun")
    dll = ctypes.WinDLL(str(args.wintun), use_last_error=True)
    dll.WintunOpenAdapter.argtypes = [ctypes.c_wchar_p]
    dll.WintunOpenAdapter.restype = ctypes.c_void_p
    dll.WintunCloseAdapter.argtypes = [ctypes.c_void_p]
    dll.WintunCloseAdapter.restype = None
    adapter = dll.WintunOpenAdapter(base["name"])
    if not adapter:
        raise ctypes.WinError(ctypes.get_last_error())
    dll.WintunCloseAdapter(adapter)
    require(base["index"] != args.egress_index and any(r["DestinationPrefix"] == "0.0.0.0/0" and
            r["ifIndex"] == args.egress_index and r["NextHop"] == str(args.gateway) for r in base["routes"]),
            "expected test egress/default gateway missing")
    networks = list(map(ipaddress.ip_network, (CAPTURE, BYPASS, "198.18.252.0/30")))
    for row in base["routes"]:
        prefix = ipaddress.ip_network(row["DestinationPrefix"], strict=False)
        require(not prefix.prefixlen or not any(prefix.overlaps(net) for net in networks if prefix.version == net.version),
                f"existing route overlaps test addresses: {prefix}")
    servers = base["dns"]["servers"]
    require((len(servers) >= 2 and len(set(servers)) == len(servers) and
             all(ipaddress.ip_address(ip).version == 4 for ip in servers)) if args.dns_mode == "static" else not servers,
            "preconfigure ordered static IPv4 resolvers or automatic DNS as selected")
    require(base["dns"]["suffix"].casefold() not in (SUFFIX, EXTERNAL_SUFFIX), "use a distinct original suffix")
    if args.dns_mode == "static":
        require(servers == base["effective_servers"] and base["dns"]["suffix"], "expected static DNS and manual suffix")
    else:
        require(not base["dns"]["suffix"], "expected automatic suffix in DHCP fixture")
    proxy = base["proxy"]
    require(proxy["flags"] != 3 and proxy["server"] and proxy["bypass"] not in ("", "<local>", "external.invalid")
            and proxy["pac"], "preconfigure distinct WinINet flags, server, bypass and PAC")
    port, dns_port = free_port(), free_port()
    owned_proxy = dict(flags=3, server=f"127.0.0.1:{port}", bypass="<local>", pac="")
    require(proxy["server"] != owned_proxy["server"], "proxy fixture matches takeover endpoint")
    recovery = case != "off-stop"
    config = f"""mixed_listen="127.0.0.1:{port}"
shutdown_timeout_secs=1
[proxy_groups.direct]
members=["DIRECT"]
[tun]
name={json.dumps(base["name"], ensure_ascii=False)}
address="198.18.252.1"
prefix=30
interface="{args.egress_index}"
auto_interface=false
auto_gateway=false
gateway="{args.gateway}"
routes=["{CAPTURE}"]
bypass=["{BYPASS}"]
[dns]
enable=true
hijack=true
fake_ip=false
listen=["127.0.0.1:{dns_port}"]
system_takeover=true
route_system_dns=false
[dns.magic_dns]
enable=true
domain="{SUFFIX}"
[experimental]
network_recovery={str(recovery).lower()}
"""
    runtime = root / "runtime"
    private_directory(runtime)
    def records():
        return sorted((runtime / "network-recovery").glob("*.json"))

    with contextlib.ExitStack() as stack:
        def start(name, text, directory):
            proc = Core(args, name, text, directory)
            stack.callback(proc.cleanup)
            proc.ready()
            return proc
        core = start("owner", config, runtime)
        core.toggle("system-proxy")
        require(proxy_state() == owned_proxy, "proxy takeover differs from expected")
        guardian = None
        children = [p for p in psutil.Process(core.child.pid).children() if "--network-guardian" in p.cmdline()]
        require(len(children) == int(recovery) and len(records()) == int(recovery), "unexpected guardian or journal")
        if recovery:
            guardian = children[0]
            require(Path(guardian.exe()).samefile(core.binary) and
                    Path(guardian.cmdline()[2]).samefile(records()[0]), "unexpected guardian identity")
            handle = _winapi.OpenProcess(_winapi.SYNCHRONIZE | 0x1000,
                                         False, guardian.pid)
            stack.callback(_winapi.CloseHandle, handle)
            def guardian_exit():
                require(_winapi.WaitForSingleObject(handle, 60000) == 0, "guardian did not exit")
                return _winapi.GetExitCodeProcess(handle)
        if case == "partial-kill":
            enabling = subprocess.Popen([core.binary, "--runtime", core.control, "tun", "on"], env=core.env,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                wait_until(lambda: dns_state(guid)["servers"] == [DNS], "first DNS write not observed", .005)
                psutil.Process(core.child.pid).suspend()
                require(dns_state(guid)["suffix"] == base["dns"]["suffix"], "missed partial-write window")
                items = json.loads(records()[0].read_bytes())["resources"]
                properties = [item["resource"]["change"]["apply"] for item in items if item["resource"]["kind"] == "DnsSetting"]
                require(len(properties) == 1 and properties[0][-1] == DNS, "suffix already prepared or server not journaled")
                report["partial_properties"] = properties
                live = report["active"] = snapshot(guid)
                set_test_suffix(guid, EXTERNAL_SUFFIX)
            finally:
                core.child.kill()
                enabling.wait(30)
        else:
            core.toggle("tun")
            live = snapshot(guid)
            report["active"] = live
            require(live["dns"] == {"servers": [DNS], "suffix": SUFFIX} and live["proxy"] == owned_proxy,
                    "incomplete DNS or proxy takeover")
            require(live["effective_servers"] == [DNS] and live["effective_suffix"] == SUFFIX, "DNS client readback differs")
            require(len(records()) == int(recovery), "unexpected number of active recovery journals")
            if case == "compete":
                private_directory(root / "other-runtime")
                other = start("other", config.replace(f"127.0.0.1:{port}", f"127.0.0.1:{free_port()}")
                              .replace(f'listen=["127.0.0.1:{dns_port}"]', f'listen=["127.0.0.1:{free_port()}"]')
                              .replace(SUFFIX, "contender.invalid").replace('prefix=30', 'prefix=29'),
                              root / "other-runtime")
                for resource, reason in (("system-proxy", "another Astra instance is managing"),
                                         ("tun", "open existing Windows TUN")):
                    attempt = other.toggle(resource, check=False)
                    diagnostic = attempt.stdout + attempt.stderr + other.control.with_suffix(".log").read_text(encoding="utf-8")
                    require(attempt.returncode != 0 and reason in diagnostic,
                            f"second {resource} takeover did not report the expected ownership conflict")
                    require(snapshot(guid) == live, f"failed {resource} takeover changed network state")
                require(other.stop() == 0 and snapshot(guid) == live, "contender disturbed original owner")
            if case == "double-kill":
                owner = psutil.Process(core.child.pid)
                owner.suspend()
                try:
                    guardian.kill()
                    report["guardian_exit_code"] = guardian_exit()
                finally:
                    core.child.kill()
            elif case == "kill":
                core.child.kill()
            else:
                if case == "proxy-conflict":
                    set_bypass("external.invalid")
                if case == "on-stop":
                    guardian.suspend()
                    try:
                        core.stop()
                        require(not records() and snapshot(guid) == base, "stop depended on suspended guardian")
                    finally:
                        guardian.resume()
                else:
                    core.stop()

        for prefix, index, hop in [(CAPTURE, live["index"], "0.0.0.0"), (BYPASS, args.egress_index, str(args.gateway))]:
            require(any(r["DestinationPrefix"] == prefix and r["ifIndex"] == index and r["NextHop"] == hop
                        for r in live["routes"]), f"missing managed route: {prefix}")
        code = core.child.wait(60)
        report["exit_code"] = code
        killed = case in ("kill", "double-kill", "partial-kill")
        require((code != 0) if killed or case == "proxy-conflict" else (code == 0), f"unexpected exit code: {code}")
        if case == "double-kill":
            require(records() and dns_state(guid)["servers"] == [DNS], "double kill left no outstanding recovery")
            restarted = start("restart", config, runtime)
            require(restarted.stop() == 0, "restarted core did not stop cleanly")
        expected = dict(base)
        if case == "proxy-conflict":
            expected["proxy"] = dict(proxy, bypass="external.invalid")
        elif case == "partial-kill":
            expected.update(dns=dict(base["dns"], suffix=EXTERNAL_SUFFIX), effective_suffix=EXTERNAL_SUFFIX)
        if recovery:
            if case != "double-kill":
                report["guardian_exit_code"] = guardian_exit()
                require(report["guardian_exit_code"] == int(case == "proxy-conflict"), "unexpected guardian exit code")
            notice = core.control.with_suffix(".recovery.json")
            def settled():
                if not notice.exists():
                    return False
                status = json.loads(notice.read_bytes())
                if case == "proxy-conflict":
                    return status["state"].lower() == "conflict" and len(records()) == 1
                return status["state"].lower() == "recovered" and not records()
            wait_until(settled, "expected final recovery state not observed")
        report.update(after=snapshot(guid), journals=[p.name for p in records()])
        require(len(records()) == int(case == "proxy-conflict"), "unexpected outstanding recovery journal")
        require(report["after"] == expected, "network differs from expected; compare before/active/after")
        sidecar = core.control.with_suffix(".system-proxy-state.toml")
        require(sidecar.exists() == (case == "proxy-conflict"), "unexpected proxy snapshot after shutdown")
        if case == "partial-kill":
            set_test_suffix(guid, base["dns"]["suffix"])
            require(snapshot(guid) == base, "could not reset external fixture suffix")
        if case == "proxy-conflict":
            pending = json.loads(records()[0].read_bytes())["resources"]
            require([item["resource"]["kind"] for item in pending] == ["SystemProxy"], "unrelated recovery still pending")
            set_bypass(proxy["bypass"])
            core.cli("--recover-network", records()[0])
            require(not records() and not sidecar.exists() and snapshot(guid) == base, "explicit conflict resolution failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=CASES)
    parser.add_argument("--dns-mode", required=True, choices=("static", "dhcp"))
    parser.add_argument("--adapter-guid", required=True, type=uuid.UUID)
    parser.add_argument("--egress-index", required=True, type=int)
    parser.add_argument("--gateway", required=True, type=ipaddress.IPv4Address)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--wintun", required=True, type=Path)
    parser.add_argument("--output-dir", required=True, type=Path)
    parser.add_argument("--disposable-vm", required=True, action="store_true")
    args = parser.parse_args()
    require(os.name == "nt" and ctypes.windll.shell32.IsUserAnAdmin(), "requires an elevated disposable Windows VM")
    args.binary = args.binary.resolve(strict=True)
    args.wintun = args.wintun.resolve(strict=True)
    args.output_dir = args.output_dir.resolve()
    private_directory(args.output_dir)
    report = {"case": args.case, "dns_mode": args.dns_mode, "guid": str(args.adapter_guid), "passed": False}
    try:
        exercise(args, report)
        report["passed"] = True
    finally:
        (args.output_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
