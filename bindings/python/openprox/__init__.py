"""Synchronous Python bindings for OpenProx. Blocking calls release the GIL."""
from __future__ import annotations

import ctypes as c
import os
import sys
import weakref
from pathlib import Path


class Transport:
    LAN = ""
    BLUETOOTH = "ble"
    AUTO = "auto"
    DIRECT = "direct"


class OpenProxError(Exception):
    """An operation failed or its resource was closed."""


class _Reply(c.Structure):
    _fields_ = [("value", c.c_int64), ("data", c.c_void_p), ("length", c.c_size_t)]


def _load() -> c.CDLL:
    name = {"darwin": "libopenprox_native.dylib", "win32": "openprox_native.dll"}.get(
        sys.platform, "libopenprox_native.so"
    )
    local = Path(__file__).resolve().parents[3] / "target" / "release" / name
    return c.CDLL(os.environ.get("OPENPROX_LIB", str(local)))


_lib = _load()
_lib.opx_call.argtypes = [c.c_uint32, c.c_char_p, c.c_char_p, c.c_size_t, c.c_char_p]
_lib.opx_call.restype = _Reply
_lib.opx_free.argtypes = [_Reply]
_lib.opx_free.restype = None
_lib.opx_close.argtypes = [c.c_uint32]
_lib.opx_close.restype = None


def _call(handle: int, op: str, data: bytes | str = b"", option: str = "") -> tuple[int, bytes]:
    if "\x00" in option:
        raise ValueError("NUL in name or address")
    raw = data.encode() if isinstance(data, str) else bytes(data)
    reply = _lib.opx_call(handle, op.encode(), raw, len(raw), option.encode())
    try:
        payload = c.string_at(reply.data, reply.length)
        if reply.value < 0:
            raise OpenProxError(payload.decode())
        return reply.value, payload
    finally:
        _lib.opx_free(reply)


class _Resource:
    def __init__(self, handle: int):
        self._handle = handle
        self._release = weakref.finalize(self, _lib.opx_close, handle)

    def close(self) -> None:
        self._release()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


class NearbyLink(_Resource):
    """One application-supplied packet path to a single peer. Forward whole packets."""

    def pull(self) -> bytes:
        return _call(self._handle, "pull")[1]

    def push(self, packet: bytes) -> None:
        _call(self._handle, "push", packet)

    def pair(self, invitation: str) -> Session:
        return Session(_call(self._handle, "pair", invitation)[0])

    def connect(self, name: str) -> Session:
        return Session(_call(self._handle, "connect", name)[0])


class _Endpoint(_Resource):
    def open_nearby_link(self, medium: str = "nearby") -> NearbyLink:
        return NearbyLink(_call(self._handle, "link", medium)[0])


class Nearby(_Endpoint):
    def discovery_hint(self, invitation_or_name: str) -> bytes:
        return _call(self._handle, "hint", invitation_or_name)[1]

    @classmethod
    def open(cls, directory: str | Path) -> Nearby:
        return cls(_call(0, "open", str(directory))[0])

    def hold_webrtc(self, session: Session, ice_servers: tuple[str, ...] = ()) -> None:
        """Offer a WebRTC path to a host running serve_webrtc. Blocks until the path ends."""
        _call(self._handle, "webrtc", "\n".join(ice_servers), str(session._handle))

    def id(self) -> bytes:
        return _call(self._handle, "id")[1]

    def advertise(self, name: str, address: str = "") -> Service:
        return Service(_call(self._handle, "advertise", name, address)[0])

    def pair(self, invitation: str, address: str = "") -> Session:
        return Session(_call(self._handle, "pair", invitation, address)[0])

    def connect(self, name: str, address: str = "") -> Session:
        return Session(_call(self._handle, "connect", name, address)[0])

    def follow(self, name: str, address: str = "") -> Connections:
        return Connections(_call(self._handle, "follow", name, address)[0])

    def forget(self, name: str) -> None:
        _call(self._handle, "forget", name)

    def revoke(self, name: str, peer: bytes) -> None:
        _call(self._handle, "revoke", peer, name)


class Service(_Endpoint):
    def discovery_hint(self) -> bytes:
        return _call(self._handle, "hint")[1]

    def serve_webrtc(self, session: Session, ice_servers: tuple[str, ...] = ()) -> None:
        """Answer a session's WebRTC offers. Blocks, then raises when the session closes."""
        _call(self._handle, "webrtc", "\n".join(ice_servers), str(session._handle))

    def has_bluetooth(self) -> bool:
        return _call(self._handle, "bluetooth")[1] == bytes([1])

    def address(self) -> str:
        return _call(self._handle, "address")[1].decode()

    def invite(self) -> str:
        return _call(self._handle, "invite")[1].decode()

    def accept(self) -> Session:
        return Session(_call(self._handle, "accept")[0])


class Connections(_Resource):
    def next(self) -> Session:
        return Session(_call(self._handle, "next")[0])


class Session(_Resource):
    def path(self) -> str:
        return _call(self._handle, "path")[1].decode()

    def peer(self) -> bytes:
        return _call(self._handle, "peer")[1]

    def send(self, data: bytes | str) -> None:
        _call(self._handle, "send", data)

    def recv(self) -> bytes:
        return _call(self._handle, "recv")[1]

    def send_datagram(self, data: bytes) -> None:
        _call(self._handle, "send_datagram", data)

    def recv_datagram(self) -> bytes:
        return _call(self._handle, "recv_datagram")[1]

    def open_stream(self) -> SendStream:
        return SendStream(_call(self._handle, "open_stream")[0])

    def accept_stream(self) -> ReceiveStream:
        return ReceiveStream(_call(self._handle, "accept_stream")[0])


class SendStream(_Resource):
    def write(self, data: bytes) -> None:
        _call(self._handle, "write", data)

    def finish(self) -> None:
        _call(self._handle, "finish")
        self.close()


class ReceiveStream(_Resource):
    def read(self) -> bytes:
        """Return up to 64 KiB, or empty bytes at EOF."""
        return _call(self._handle, "read")[1]

    def __iter__(self):
        return iter(self.read, b"")
