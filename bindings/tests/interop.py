"""Run each guest in a separate process against the Python host on loopback."""
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "bindings/python"))
from openprox import Nearby, OpenProxError

GUESTS = {
    "Node.js": ["node", str(ROOT / "bindings/tests/guest.cjs")],
    "Go": [str(ROOT / "target/guest-go")],
    "C++": [str(ROOT / "target/guest-cpp")],
}
DATA = bytes([0, 255, 128, 1])
BULK = DATA * 32769


def exchange(host, listener):
    with listener.accept() as first:
        assert first.path() == "lan"
        peer = first.peer()
        assert first.recv() == peer
        first.send(host.id())

    with listener.accept() as session:
        assert session.peer() == peer
        assert session.recv() == DATA
        session.send(DATA)
        assert session.recv_datagram() == DATA
        session.send_datagram(DATA)
        with session.accept_stream() as reader:
            assert b"".join(reader) == BULK
        with session.open_stream() as writer:
            writer.write(BULK)
            writer.finish()
        assert session.recv() == b"ok"
        session.send("done")
        # Let the guest acknowledge receipt before destroying the endpoint.
        try:
            session.recv()
        except OpenProxError:
            pass
    host.revoke("interop", peer)


def case(command):
    with tempfile.TemporaryDirectory() as tmp, Nearby.open(Path(tmp) / "host") as host:
        with host.advertise("interop", "127.0.0.1:0") as listener:
            assert not listener.has_bluetooth()
            args = [*command, str(Path(tmp) / "guest"), listener.address()]
            with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
                def expire():
                    listener.close()
                    if child.poll() is None:
                        child.kill()

                timer = threading.Timer(20, expire)
                timer.start()
                try:
                    child.stdin.write(listener.invite().encode() + b"\n")
                    child.stdin.close()
                    exchange(host, listener)
                    assert child.wait(timeout=5) == 0
                    assert child.stdout.read().strip() == b"ok"
                finally:
                    timer.cancel()
                    if child.poll() is None:
                        child.kill()


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Assertions must be enabled")
    for language, command in GUESTS.items():
        case(command)
        print(f"{language} ↔ Python passed", flush=True)
