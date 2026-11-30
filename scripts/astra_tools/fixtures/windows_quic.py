"""A local authenticated QUIC echo exchange for the Windows netfilter2 acceptance test."""
import asyncio
import ipaddress
import os
from pathlib import Path
import shutil
import socket
import sys
import time

from aioquic.asyncio import serve
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.connection import QuicConnection
from aioquic.quic.events import ConnectionTerminated, HandshakeCompleted, StreamDataReceived


def copied_interpreter(directory):
    directory.mkdir()
    # Resolve venv launchers to a real, distinct executable path for capture.
    dest = directory / "quic-client.exe"
    shutil.copyfile(sys._base_executable, dest)
    return dest


def client(host, port, ca):
    # A blocking UDP socket keeps the probe independent of asyncio's Windows TCP self-pipe.
    config = QuicConfiguration(is_client=True, alpn_protocols=["astra-test"], server_name="localhost")
    config.load_verify_locations(cafile=str(ca))
    connection = QuicConnection(configuration=config)
    family = socket.AF_INET6 if ":" in host else socket.AF_INET
    peer = socket.getaddrinfo(host, port, family, socket.SOCK_DGRAM, flags=socket.AI_NUMERICHOST)[0][4]
    payload, reply = os.urandom(65536), bytearray()
    stream = connection.get_next_available_stream_id()
    with socket.socket(family, socket.SOCK_DGRAM) as udp:
        deadline = time.monotonic() + 15
        connection.connect(peer, time.monotonic())
        while time.monotonic() < deadline:
            while event := connection.next_event():
                if isinstance(event, HandshakeCompleted):
                    connection.send_stream_data(stream, payload, end_stream=True)
                elif isinstance(event, StreamDataReceived) and event.stream_id == stream:
                    reply.extend(event.data)
                    if event.end_stream:
                        if reply != payload:
                            raise RuntimeError("QUIC echo payload mismatch")
                        return
                elif isinstance(event, ConnectionTerminated):
                    raise RuntimeError(f"QUIC connection terminated: {event.reason_phrase}")
            for packet, destination in connection.datagrams_to_send(time.monotonic()):
                udp.sendto(packet, destination)
            wake = min(connection.get_timer() or deadline, deadline)
            udp.settimeout(max(wake - time.monotonic(), .001))
            try:
                packet, source = udp.recvfrom(65535)
                connection.receive_datagram(packet, source, time.monotonic())
            except TimeoutError:
                connection.handle_timer(time.monotonic())
        raise TimeoutError("QUIC echo did not complete")


async def exchange(directory, executable, upstream, *, host="127.0.0.1", fixture_only=False):
    from astra_tools.fixtures.protocols import tls_material
    cert, key = tls_material(directory)
    config = QuicConfiguration(is_client=False, alpn_protocols=["astra-test"])
    config.load_cert_chain(str(cert), str(key))

    async def echo(reader, writer):
        while data := await reader.read(65536):
            writer.write(data)
        writer.write_eof()

    tasks = set()
    def accept_stream(reader, writer):
        task = asyncio.create_task(echo(reader, writer))
        tasks.add(task)
        task.add_done_callback(tasks.discard)

    ip = ipaddress.ip_address(host)
    with socket.socket(socket.AF_INET if ip.version == 4 else socket.AF_INET6, socket.SOCK_DGRAM) as reserved:
        reserved.bind((host, 0))
        virtual_port = reserved.getsockname()[1]
        server = await serve("127.0.0.1", 0, configuration=config, stream_handler=accept_stream)
        try:
            real = server._transport.get_extra_info("sockname")
            header = bytes((0, 0, 0, 1 if ip.version == 4 else 4)) + ip.packed + virtual_port.to_bytes(2, "big")
            upstream.quic_redirect = header, real
            # The real server port is available only to the selected SOCKS exit.
            client_host, port = real[:2] if fixture_only else (host, virtual_port)
            env = dict(os.environ, PYTHONHOME=sys.base_prefix, PYTHONPATH=os.pathsep.join(sys.path),
                       PATH=sys.base_prefix + os.pathsep + os.environ.get("PATH", ""))
            child = await asyncio.create_subprocess_exec(str(executable), __file__, client_host, str(port),
                                                        str(directory / "ca.pem"), env=env)
            try:
                code = await asyncio.wait_for(child.wait(), 25)
                if code:
                    raise RuntimeError(f"QUIC client exited with code {code}")
            finally:
                if child.returncode is None:
                    child.kill()
                    await child.wait()
        finally:
            upstream.quic_redirect = None
            server.close()
            if tasks:
                await asyncio.gather(*tasks, return_exceptions=True)


if __name__ == "__main__":
    client(sys.argv[1], int(sys.argv[2]), Path(sys.argv[3]))

