"""A local authenticated QUIC echo exchange for the Windows WFP acceptance test."""
import asyncio
import os
from pathlib import Path
import shutil
import socket
import sys

from aioquic.asyncio import connect, serve
from aioquic.quic.configuration import QuicConfiguration


def copied_interpreter(directory):
    directory.mkdir()
    # Resolve venv launchers to a real, distinct executable path for ALE_APP_ID.
    dest = directory / "quic-client.exe"
    shutil.copyfile(sys._base_executable, dest)
    return dest


async def client(port, ca):
    config = QuicConfiguration(is_client=True, alpn_protocols=["astra-test"], server_name="localhost")
    config.load_verify_locations(cafile=str(ca))
    async with connect("127.0.0.1", port, configuration=config) as connection:
        incoming, outgoing = await connection.create_stream()
        payload = os.urandom(65536)
        outgoing.write(payload)
        outgoing.write_eof()
        if await incoming.readexactly(len(payload)) != payload:
            raise RuntimeError("QUIC echo payload mismatch")


async def exchange(directory, executable, upstream, *, fixture_only=False):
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

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as reserved:
        reserved.bind(("127.0.0.1", 0))
        virtual_port = reserved.getsockname()[1]
        server = await serve("127.0.0.1", 0, configuration=config, stream_handler=accept_stream)
        try:
            real = server._transport.get_extra_info("sockname")
            header = b"\x00\x00\x00\x01\x7f\x00\x00\x01" + virtual_port.to_bytes(2, "big")
            upstream.quic_redirect = header, real
            # The real server port is available only to the selected SOCKS exit.
            port = real[1] if fixture_only else virtual_port
            env = dict(os.environ, PYTHONHOME=sys.base_prefix, PYTHONPATH=os.pathsep.join(sys.path),
                       PATH=sys.base_prefix + os.pathsep + os.environ.get("PATH", ""))
            child = await asyncio.create_subprocess_exec(str(executable), __file__, str(port),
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
    asyncio.run(asyncio.wait_for(client(int(sys.argv[1]), Path(sys.argv[2])), 15))

