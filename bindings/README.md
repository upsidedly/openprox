# Language bindings

The bindings use the [Rust implementation](../src/lib.rs) in the application process. TypeScript uses a Node-API addon. Python, Go, C++, Swift and Java use a common C interface. Swift adds peer-to-peer Wi-Fi, L2CAP and hotspot adapters. Java adds Android Bluetooth and Wi-Fi adapters. See the [mobile setup guide](../docs/routerless.md#mobile-applications) for build and permission requirements.

TypeScript, Python, Go and C++ also expose a packet interface. An application that manages its own radio can attach it with `openNearbyLink` (`open_nearby_link` in Python and C++) and forward whole packets.

## Build from source

Run the commands from the repository root. Use a recent stable Rust toolchain and a native C compiler. These instructions assume a standard Cargo target directory on macOS or Linux. The bindings have been exercised on macOS arm64. No registry installation is required for OpenProx itself.

```sh
# Python, Go and C++
cargo build --locked --release -p openprox-native

# TypeScript on Node.js 20 or later
cargo build --locked --release -p openprox-node
npm --prefix bindings/typescript ci
npm --prefix bindings/typescript run build
```

Each device needs its own private identity directory. The host opens the directory, advertises a service, creates an invitation and passes it to the intended client through a trusted channel. The client calls `pair` once and can use `connect` on subsequent launches. Pairing returns a live session. An invitation is a short-lived credential and should stay out of logs, shell arguments and version control.

## Transport selection

The default is LAN discovery. To include Bluetooth, add `--features bluetooth` to the two Cargo build commands above and rebuild the Node package after compiling its addon. Use the same transport argument for advertising and connecting. The [radio guide](../docs/routerless.md) describes requirements and selection order.

| Binding | Bluetooth host | Automatic client after pairing | Host Bluetooth status |
| --- | --- | --- | --- |
| Python | `device.advertise(name, Transport.BLUETOOTH)` | `device.connect(name, Transport.AUTO)` | `service.has_bluetooth()` |
| TypeScript | `await device.advertise(name, Transport.Bluetooth)` | `await device.connect(name, Transport.Auto)` | `await service.hasBluetooth()` |
| Go | `device.Listen(name, openprox.Bluetooth)` | `device.ConnectAt(name, openprox.Auto)` | `service.HasBluetooth()` |
| C++ | `device.advertise(name, openprox::transport::bluetooth)` | `device.connect(name, openprox::transport::automatic)` | `service.has_bluetooth()` |

Import `Transport` alongside `Nearby` in Python and TypeScript. The same second argument applies to `pair` and `follow` (Go uses `PairAt` and `FollowAt`). A Bluetooth-only service has no IPv4 address. Querying its address returns an error.

Automatic sessions can switch paths without returning a new session object. Inspect the active path using `session.path()` in Rust, Python and C++, `await session.path()` in TypeScript, `session.Path()` in Go, or `session.activePath()` in Swift and Java. These calls return `lan`, `ble`, `l2cap`, `classic`, `peer-wifi`, `wifi-direct`, `hotspot` or `webrtc`. An application-supplied link with no declared medium returns `nearby`. See [automatic selection](../docs/routerless.md#automatic-selection) for the comparison policy and fallback behavior.

### WebRTC

Add `--features webrtc` to the Cargo build commands to include WebRTC data channels. The host answers offers for a session and the client holds the path open. Both calls block, so run each on its own thread or task. Setup messages travel over the existing session. The following Python calls have equivalents in TypeScript (`serveWebRTC`, `holdWebRTC`), Go (`ServeWebRTC`, `HoldWebRTC`) and C++ (`serve_webrtc`, `hold_webrtc`).

```python
# Host, after service.accept()
Thread(target=service.serve_webrtc, args=(session,), daemon=True).start()
# Client, after device.connect(...)
Thread(target=device.hold_webrtc, args=(session,), daemon=True).start()
```

The primary session must use Bluetooth, a direct link or automatic mode. A plain LAN session cannot change paths. Pass STUN URLs as the second argument if the peers need to reach one another across separate networks.

## Python

Use Python 3.10 or later. Set `PYTHONPATH="$PWD/bindings/python"` when running from the checkout. For a separate installation, install the local package from `bindings/python` and set `OPENPROX_LIB` to the absolute path of the compiled `libopenprox_native.dylib` or `libopenprox_native.so`.

```python
from openprox import Nearby

def serve(present_invitation):
    with Nearby.open(".openprox/host") as device:
        with device.advertise("telemetry") as service:
            present_invitation(service.invite())
            with service.accept() as session:
                payload = session.recv()
                session.send(payload)
```

The caller supplies a function that presents the invitation privately. Calls are synchronous and release the Python GIL during native I/O. For asyncio applications, use `asyncio.to_thread` for blocking calls. Failures raise `OpenProxError`.

## TypeScript

Import the built package from the checkout or install it locally with `npm install /path/to/openprox/bindings/typescript` after building. The compiled addon must match the target OS and architecture. The API uses promises and Node.js buffers. It requires a Node.js runtime.

```ts
import { Nearby } from "openprox";

export async function exchange(invitation: string) {
  const device = await Nearby.open(".openprox/client");
  try {
    const session = await device.pair(invitation);
    try {
      await session.send(new Uint8Array([0, 255, 128, 1]));
      return await session.recv();
    } finally {
      session.close();
    }
  } finally {
    device.close();
  }
}
```

## Go

Use Go 1.22 or later with cgo enabled. Add the following lines to the consuming application's `go.mod`, adjusting the relative path to the checkout. Keep the checkout and its built native library available at runtime.

```go
require github.com/upsidedly/openprox/bindings/go v0.0.0
replace github.com/upsidedly/openprox/bindings/go => ../openprox/bindings/go
```

```go
package client

import opx "github.com/upsidedly/openprox/bindings/go"

func Exchange(invitation string, payload []byte) ([]byte, error) {
    device, err := opx.Open(".openprox/client")
    if err != nil { return nil, err }
    defer device.Close()

    session, err := device.Pair(invitation)
    if err != nil { return nil, err }
    defer session.Close()

    if err := session.Send(payload); err != nil { return nil, err }
    return session.Recv()
}
```

## C++

Use a C++17 compiler. Keep the header in the checkout so it can include the C declarations. From the repository root, compile a program containing `main` with the following flags.

```sh
c++ -std=c++17 -Ibindings/cpp client.cpp -Ltarget/release -lopenprox_native \
    -Wl,-rpath,"$PWD/target/release" -o client
```

```cpp
#include "openprox.hpp"

std::string exchange(std::string_view invitation, std::string_view payload) {
    openprox::Nearby device(".openprox/client");
    auto session = device.pair(invitation);
    session.send(payload);
    return session.recv();
}
```

C++ objects are move-only and close on destruction. Failures throw standard exceptions. Strings carry arbitrary bytes. Supply an explicit length for binary data containing a zero byte.

## API reference

| Operation | Python and C++ | TypeScript | Go |
| --- | --- | --- | --- |
| Local public key | `id()` | `id()` | `ID()` |
| Publish a service | `advertise(name)` | `advertise(name)` | `Advertise(name)` |
| Listener endpoint | `address()` | `address()` | `Address()` |
| Issue an invitation | `invite()` | `invite()` | `Invite()` |
| Accept a guest | `accept()` | `accept()` | `Accept()` |
| First connection | `pair(invitation)` | `pair(invitation)` | `Pair(invitation)` |
| Known host | `connect(name)` | `connect(name)` | `Connect(name)` |
| Reconnect on loss | `follow(name)`, `next()` | `follow(name)`, `next()` | `Follow(name)`, `Next()` |
| Remote public key | `peer()` | `peer()` | `Peer()` |
| Messages | `send`, `recv` | `send`, `recv` | `Send`, `Recv` |
| Datagrams | `send_datagram`, `recv_datagram` | `sendDatagram`, `recvDatagram` | `SendDatagram`, `RecvDatagram` |
| Outbound stream | `open_stream`, `write`, `finish` | `openStream`, `write`, `finish` | `OpenStream`, `Write`, `Finish` |
| Inbound stream | `accept_stream`, `read` | `acceptStream`, `read` | `AcceptStream`, `ReadChunk` |
| Remove host pin | `forget(name)` | `forget(name)` | `Forget(name)` |
| Remove guest authorization | `revoke(name, peer)` | `revoke(name, peer)` | `Revoke(name, peer)` |

For explicit addressing, pass an IPv4 endpoint as the second argument to `advertise`, `pair`, `connect` or `follow`. In Go use `Listen`, `PairAt`, `ConnectAt` or `FollowAt`. A listener at `127.0.0.1:0` selects a free loopback port. Pass its reported address to the client. This avoids multicast while retaining key verification.

A follow handle yields the first session on `next()`. Each subsequent call waits for the previous connection to close and reconnects. No messages are replayed. A stream read returns up to 64 KiB. An empty read signals EOF. Finish the outgoing stream and wait for an application acknowledgment before closing the session if delivery matters.

Close each resource when finished. Closing a listener interrupts a pending accept. Closing a session interrupts pending receives. Revocation affects future connections. It does not disconnect an active session.

## Interoperability check

After building both adapters, run the following from the repository root. The check requires Python, Node.js, Go with cgo and a C++17 compiler. It uses isolated temporary identities and ephemeral loopback ports.

```sh
sh bindings/tests/build.sh
python3 bindings/tests/interop.py
```

The Node.js, Go and C++ guests each pair with a Python host, verify both identities and reconnect. The peers exchange binary messages, datagrams and a 131,076-byte stream in each direction. Each guest also checks that the binding rejects oversized datagrams.
