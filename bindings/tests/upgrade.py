"""Exercise the mobile upgrade bridge with two isolated, in-memory packet paths."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from openprox import Nearby, OpenProxError, Session, Transport, _Resource, _call


def forward(source, destination, delay):
    while True:
        try:
            packet = _call(source, "pull")[1]
            if delay:
                time.sleep(delay)
            _call(destination, "push", packet)
        except OpenProxError:
            return


def test_nearby():
    def pump(source, destination):
        try:
            while True:
                destination.push(source.pull())
        except OpenProxError:
            return

    with tempfile.TemporaryDirectory() as directory, ThreadPoolExecutor(4) as pool, ExitStack() as stack:
        device = stack.enter_context(Nearby.open(Path(directory) / "client"))
        host = stack.enter_context(Nearby.open(Path(directory) / "host"))
        service = stack.enter_context(host.advertise("mobile", Transport.DIRECT))
        invitation = service.invite()
        assert device.discovery_hint(invitation) == service.discovery_hint()
        for pairing in (True, False):
            with device.open_nearby_link() as a, service.open_nearby_link() as b:
                pool.submit(pump, a, b)
                pool.submit(pump, b, a)
                with (a.pair(invitation) if pairing else a.connect("mobile")) as session, service.accept() as peer:
                    assert session.path() == peer.path() == "nearby"
                    assert device.discovery_hint("mobile") == service.discovery_hint()
                    session.send(b"pair" if pairing else b"resume")
                    assert peer.recv() == (b"pair" if pairing else b"resume")
        print("Nearby pairing, hints and reconnect passed")


def test_switch(candidate, expected, webrtc=False):
    with tempfile.TemporaryDirectory() as directory, ThreadPoolExecutor(8) as pool, ExitStack() as stack:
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
        if webrtc:
            pool.submit(service.serve_webrtc, peer)
            pending = pool.submit(device.hold_webrtc, session)
        else:
            link = wire(candidate, 0)
            pending = pool.submit(_call, session._handle, "upgrade", b"", str(link))
        deadline = time.monotonic() + 15
        while session.path() != expected:
            if pending.done():
                pending.result()
                raise AssertionError("candidate was not selected")
            assert time.monotonic() < deadline
            time.sleep(0.01)
        assert peer.path() == expected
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
        test_nearby()
        test_switch("", "peer-wifi")
        for medium in ("nearby", "l2cap", "classic", "wifi-direct", "hotspot"):
            test_switch(medium, medium)
        try:
            test_switch("", "webrtc", webrtc=True)
        except OpenProxError as error:
            if "without the webrtc feature" not in str(error):
                raise
            print("WebRTC skipped: not in this build")
    else:
        subprocess.run([sys.executable, __file__, "--worker"], timeout=60, check=True)
