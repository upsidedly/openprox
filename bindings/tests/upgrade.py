"""Exercise the mobile upgrade bridge with two isolated, in-memory packet paths."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from openprox import Nearby, OpenProxError, Session, _Resource, _call


def forward(source, destination, delay):
    while True:
        try:
            packet = _call(source, "pull")[1]
            if delay:
                time.sleep(delay)
            _call(destination, "push", packet)
        except OpenProxError:
            return


def test_switch():
    with tempfile.TemporaryDirectory() as directory, ThreadPoolExecutor(5) as pool, ExitStack() as stack:
        device = stack.enter_context(Nearby.open(Path(directory) / "client"))
        host = stack.enter_context(Nearby.open(Path(directory) / "host"))
        service = stack.enter_context(host.advertise("mobile", "direct"))

        def wire(medium, delay):
            ends = []
            for owner in (device, service):
                handle = _call(owner._handle, "link", medium)[0]
                stack.enter_context(_Resource(handle))
                ends.append(handle)
            pool.submit(forward, *ends, delay)
            pool.submit(forward, *reversed(ends), delay)
            return ends[0]

        primary = wire("ble", 0.01)
        session = Session(_call(primary, "pair", service.invite())[0])
        stack.enter_context(session)
        peer = stack.enter_context(service.accept())
        assert session.path() == peer.path() == "ble"
        link = wire("", 0)
        pending = pool.submit(_call, session._handle, "upgrade", b"", str(link))
        deadline = time.monotonic() + 5
        while session.path() != "peer-wifi":
            if pending.done():
                pending.result()
                raise AssertionError("candidate was not selected")
            assert time.monotonic() < deadline
            time.sleep(0.01)
        assert peer.path() == "peer-wifi"
        session.send(b"after upgrade")
        assert peer.recv() == b"after upgrade"
        session.close()
        try:
            pending.result(timeout=2)
        except OpenProxError as error:
            assert "closed" in str(error)
        print("Mobile upgrade, path reporting and cancellation passed")


if __name__ == "__main__":
    if "--worker" in sys.argv:
        test_switch()
    else:
        subprocess.run([sys.executable, __file__, "--worker"], timeout=20, check=True)
