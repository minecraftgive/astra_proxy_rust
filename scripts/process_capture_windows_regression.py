"""Run the production Windows per-executable capture path against two local SOCKS exits."""
import argparse
import asyncio
import contextlib
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import socket
import subprocess
import tempfile
import threading

from astra_tools.net import Echo, EchoServer, UdpEcho, UdpEchoServer, UdpEchoServer6, free_port
from astra_tools.windows import Core, powershell, upstream

ROOT = Path(__file__).resolve().parents[1]


def probe(binary, expected, peers):
    subprocess.run([str(binary), expected, *peers], check=True, timeout=35)


class EchoServer6(EchoServer):
    address_family = socket.AF_INET6


@contextlib.contextmanager
def direct_peers():
    with contextlib.ExitStack() as stack:
        families = []
        for host, tcp, udp in (("127.0.0.1", EchoServer, UdpEchoServer), ("::1", EchoServer6, UdpEchoServer6)):
            peers = []
            for _ in range(2):
                port = free_port()
                for server_type, handler in ((tcp, Echo), (udp, UdpEcho)):
                    server = stack.enter_context(server_type((host, port), handler))
                    threading.Thread(target=server.serve_forever, daemon=True).start()
                    stack.callback(server.shutdown)
                peers.append(f"[{host}]:{port}" if ":" in host else f"{host}:{port}")
            families.append(peers)
        yield families


def exercise(args, report):
    if os.name != "nt" or not ctypes.windll.shell32.IsUserAnAdmin():
        raise PermissionError("requires elevated native Windows and an installed signed AstraRoute driver")
    binary = args.bin_dir / "astra-core.exe"
    report["proxy_sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory() as tmp, upstream(True) as first, upstream(True) as second:
        directory = Path(tmp)
        selected = directory / "selected" / "client.exe"
        control = directory / "control" / "client.exe"
        for path in (selected, control):
            path.parent.mkdir()
        subprocess.run(["rustc", "--edition=2021", str(ROOT / "crates/astra-platform/src/test/native_echo_client.rs"),
                        "-o", str(selected)], check=True)
        shutil.copyfile(selected, control)
        with contextlib.ExitStack() as stack:
            # Reserve destinations without listening. Only the mock upstream can echo.
            families = []
            for host, family in (("127.0.0.1", socket.AF_INET), ("::1", socket.AF_INET6)):
                peers = []
                for _ in range(2):
                    tcp = stack.enter_context(socket.socket(family, socket.SOCK_STREAM))
                    port = free_port()
                    tcp.bind((host, port))
                    udp = stack.enter_context(socket.socket(family, socket.SOCK_DGRAM))
                    udp.bind((host, port))
                    peers.append(f"[{host}]:{port}" if family == socket.AF_INET6 else f"{host}:{port}")
                families.append(peers)
            listener_port = free_port()
            config = f"""socks5_listen="127.0.0.1:{listener_port}"
shutdown_timeout_secs=1
[[outbounds]]
kind="socks5"
tag="a"
server="127.0.0.1:{first.server_address[1]}"
[[outbounds]]
kind="socks5"
tag="b"
server="127.0.0.1:{second.server_address[1]}"
[proxy_groups.route]
mode="select"
members=["b"]
[process_bindings.{json.dumps(str(selected), ensure_ascii=False)}]
kind="proxy"
tag="route"
"""
            from astra_tools.fixtures.windows_quic import copied_interpreter, exchange
            quic_client = copied_interpreter(directory / "quic")
            config += f'\n[process_bindings.{json.dumps(str(quic_client))}]\nkind="proxy"\ntag="b"\n'
            (args.output_dir / "wfp.routing.toml").write_text('default_action="proxy:a"\n', encoding="utf-8")
            (args.output_dir / "contender.routing.toml").write_text('default_action="proxy:a"\n', encoding="utf-8")
            core = Core(args, args.output_dir, config, "wfp")
            try:
                core.ready()
                subprocess.run([core.binary, "--runtime", core.control, "snapshot"], check=True, timeout=30,
                               stdout=subprocess.DEVNULL)
                contender = Core(args, args.output_dir, config.replace(f":{listener_port}", f":{free_port()}", 1), "contender")
                try:
                    if contender.child.wait(timeout=20) == 0 or "claim application" not in contender.log_path.read_text(encoding="utf-8"):
                        raise AssertionError("second instance did not reject the executable claim")
                finally:
                    contender.close()
                report["checks"].append("second instance cannot take over the active binding")
                for peers in families:
                    probe(selected, "allow", peers)
                if first.hits or not any(h[0] == 1 for h in second.hits) or not any(h[0] == 3 for h in second.hits):
                    raise AssertionError("TCP/UDP did not use the bound group")
                asyncio.run(exchange(directory, quic_client, second))
                report["checks"].append("QUIC TLS handshake and 64 KiB echo through the selected SOCKS UDP exit")
                counts = len(second.hits)
                for peers in families:
                    probe(control, "block", peers)
                if len(second.hits) != counts or first.hits:
                    raise AssertionError("unselected path entered a bound upstream")
                report["checks"].append("dual-stack group, connected UDP, sendto to two ports, original reply peers, same-name control")
                core.config.write_text(config.replace('tag="route"', 'tag="a"'), encoding="utf-8")
                core.command("--reload").check_returncode()
                for peers in families:
                    probe(selected, "allow", peers)
                if not any(h[0] == 1 for h in first.hits) or not any(h[0] == 3 for h in first.hits) or len(second.hits) != counts:
                    raise AssertionError("new TCP and UDP sessions did not switch to the bound node")
                report["checks"].append("runtime binding reload selects second exit")
                index = int(powershell("(Get-NetIPAddress -AddressFamily IPv4 -IPAddress 127.0.0.1).InterfaceIndex"))
                with direct_peers() as direct:
                    for name, expected in (("AstraMissing-" + str(os.getpid()), "block"), (str(index), "allow")):
                        bound = config.replace('kind="proxy"\ntag="route"', f'kind="interface"\nname="{name}"')
                        core.config.write_text(bound, encoding="utf-8")
                        core.command("--reload").check_returncode()
                        for peers in direct:
                            probe(selected, expected, peers)
                report["checks"].append("strict interface forwards on loopback and drops when the named interface is missing")
            finally:
                core.close()
            with direct_peers() as direct:
                for peers in direct:
                    probe(selected, "allow", peers)
            report["checks"].append("native direct echo works after core exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    args.output_dir = args.output_dir.resolve()
    args.output_dir.mkdir(parents=True, exist_ok=False)
    report = {"passed": False, "platform": platform.platform(), "checks": []}
    try:
        exercise(args, report)
        report["passed"] = True
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        (args.output_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
