# Routerless connections

Two devices can establish an OpenProx session without joining the same Wi-Fi network. They need one connection method in common and permission from both operating systems to use it. The application still calls `advertise`, `pair` and `connect`. An invitation identifies the service and authorizes initial access. It contains no radio address, network password or IP address.

## Choosing a connection method

| Devices | Direct path | Application interface |
| --- | --- | --- |
| iPhone, iPad or Mac with another Apple device | Peer-to-peer Wi-Fi through Network.framework | Swift `.peerToPeer` |
| Two Android devices with Wi-Fi Aware available | Wi-Fi Aware data path | Java or Kotlin `Nearby.Transport.WIFI_AWARE` |
| Android, iOS, macOS, Windows or Linux with compatible Bluetooth hardware | Bluetooth Low Energy (BLE) | Bluetooth mode in both applications |
| Devices with compatible Google Nearby Connections implementations | The SDK selects a shared method and can upgrade it during use | [GoogleNearby in Java, Swift or C++](google-nearby.md) |
| Devices already on a reachable IPv4 network | UDP over the LAN | Default Rust and desktop APIs, Swift `.lan`, Android `LAN` |

For example, an Android phone can use Bluetooth to control a Mac. An iPhone and a Mac can use Apple peer-to-peer Wi-Fi for a higher-bandwidth connection. Apple peer-to-peer Wi-Fi and Android Wi-Fi Aware use different discovery procedures here. The built-in Bluetooth adapters share a wire format across platforms. If both applications use the Google adapter, the SDK also negotiates other methods that the devices have in common.

Start with Wi-Fi for files or live audio. The BLE adapter serializes reads and writes, so a large packet can require dozens of radio transactions. It is intended for small messages. Throughput, energy use and latency on physical devices have yet to be measured.

**Implementation status.** The radio adapters are experimental. The Rust and Swift code has been built for macOS and arm64 iOS. The Java adapters have been compiled against Android API 36. The JNI bridge has run on a desktop JVM. Android NDK packaging, Windows and Linux builds, and over-the-air operation on each platform remain unverified. OpenProx defines its own wire format. A peer running Google Nearby Connections alone cannot join an OpenProx session.

## Bluetooth demonstration

Use two devices. The host needs BLE peripheral support, including connectable advertising and a GATT server. The client needs the BLE central role. Enable Bluetooth and grant the application access on both devices. Linux builds use BlueZ and require the D-Bus development headers and pkg-config. On Windows the adapter and driver must support the desired role. On Apple systems the process needs a Bluetooth usage description. For a packaged app, see the [Apple setup](#swift-on-ios-and-macos).

Build the example on each computer. Use a private directory for each identity.

```sh
cargo build --locked --features bluetooth --example nearby
```

On the host, run the following in a POSIX shell.

```sh
OPENPROX_TRANSPORT=ble target/debug/examples/nearby .openprox/desk host classroom ping
```

On the client, run the first command and paste the private invitation at the prompt within two minutes. The terminal displays the invitation while you type. Leave the host running and use the second command to reconnect.

```sh
OPENPROX_TRANSPORT=ble target/debug/examples/nearby .openprox/phone pair classroom ping
OPENPROX_TRANSPORT=ble target/debug/examples/nearby .openprox/phone connect classroom ping
```

In PowerShell, set `$env:OPENPROX_TRANSPORT = 'ble'` and run `.\target\debug\examples\nearby.exe` with the same arguments. Leave `OPENPROX_ADDR` unset. Bluetooth mode opens no LAN socket. The example reports the measured echo time.

### Rust and desktop applications

```rust
use openprox::{Nearby, Transport};

let device = Nearby::open(private_directory)?.with_transport(Transport::Bluetooth);
let service = device.advertise("classroom").await?;
let invitation = service.invite()?.encode();
// Deliver the invitation privately to the intended client.
let session = service.accept().await?;
session.send(b"ready").await?;
```

On a second device, create a separate `Nearby` with the same transport. Call `device.pair(&invitation.parse()?).await?` once. Subsequent sessions use `device.connect("classroom").await?`. Keep the host service open. The [desktop bindings](../bindings/README.md#transport-selection) expose the same choices to Python, TypeScript, Go and C++.

### Automatic selection

Use automatic mode when an application should discover new paths during a session. For example, a controller can pair over Bluetooth while two devices establish a peer Wi-Fi link. OpenProx can move an open transfer to that link as soon as the client verifies that it reaches the same host and performs well enough.

Enable automatic mode on both devices. The host advertises on the available interfaces. All interfaces share the same identity, invitation and authorization records. The client submits the invitation only on the initial connection.

| Client | Initial selection | During a session |
| --- | --- | --- |
| Rust `Transport::Auto` and desktop bindings | Start BLE discovery, then start LAN discovery after 150 ms. The first authenticated handshake wins. | Probe the LAN from a BLE session. Platform adapters can also offer a direct Wi-Fi link through `Session::try_upgrade`. |
| Swift `.automatic` | Browse for Apple peer Wi-Fi for up to four seconds, then use the Rust automatic policy. | Continue looking for peer Wi-Fi after starting on BLE or LAN. A radio session can also probe the LAN. |
| Android `AUTO` | Try Wi-Fi Aware, then BLE, allowing five seconds for each before LAN discovery. | Continue looking for Wi-Fi Aware after starting on BLE or LAN. A radio session can also probe the LAN. |

The client repeats unsuccessful background searches after 15 seconds. It stops searching a medium while an upgrade to that medium is active. Close the session to stop its searches. These operations can activate radios, so existing applications retain LAN discovery until they explicitly select automatic mode. An explicit radio selection confines discovery to that radio.

For the terminal example, set `OPENPROX_TRANSPORT=auto` on both devices and use `follow` on the client to keep the session open. The Rust Bluetooth feature must be enabled for desktop BLE. A native application can inspect the current path while a transfer is running.

```rust
use openprox::{Nearby, Transport};

let device = Nearby::open(private_directory)?.with_transport(Transport::Auto);
let session = device.connect("classroom").await?;
session.send(b"next slide").await?;
println!("Current path is {}", session.path().as_str());
```

The path values are `ble`, `lan` and `peer-wifi`. The last value identifies the platform Wi-Fi adapter. On Apple devices the operating system can choose an existing Wi-Fi network even when peer-to-peer access is enabled.

### How a client compares paths

The client measures three consecutive 1,024-byte datagram echoes over the candidate connection. A missing or incorrect reply fails the probe. It compares their median round-trip time with the original QUIC connection’s smoothed round-trip time, which reflects traffic on the active path.

* A new path normally needs to reduce that time by more than 20 percent. This margin limits switching in response to small timing fluctuations.
* When choosing between a LAN and a new peer Wi-Fi path, the client prefers peer Wi-Fi if its measured time is at most 110 percent of the current value plus one millisecond.
* BLE can establish the first session and remain available for recovery. It is never selected as a performance upgrade.

The comparison estimates responsiveness. It cannot guarantee the highest sustained transfer rate. For instance, a BLE link may have a short round trip for a command and limited capacity for a file. The upgrade adds a second layer of QUIC framing and encryption. Each implementation should measure the resulting throughput on its target devices.

The peers retain the original connection as a fallback. The client checks the selected path every two seconds and allows three seconds for a response. The host allows six seconds between checks. If that path fails, the original path can resume carrying packets. If both paths fail, use `connect` or `follow` to start a new session. Application messages are never replayed by a reconnect.

## Mobile applications

### Swift on iOS and macOS

The [Swift package](../bindings/Package.swift) targets iOS 16 and macOS 13 or later. Add the local `bindings` directory as a Swift package dependency. Build the Rust library for the device architecture. The following commands target an arm64 iPhone or iPad with Xcode selected.

```sh
rustup target add aarch64-apple-ios
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo rustc --locked --release -p openprox-native \
  --target aarch64-apple-ios --features bluetooth --crate-type staticlib
```

Add the absolute path of `target/aarch64-apple-ios/release` to the app target's Library Search Paths. The package links `libopenprox_native.a`. For an Apple silicon Mac, substitute `aarch64-apple-darwin` for the target and use the corresponding library directory. Build for each architecture separately. A simulator build requires its own Rust target.

Declare `NSLocalNetworkUsageDescription` and list `_opx-link._udp` under `NSBonjourServices` for peer Wi-Fi. Include `_openprox._udp` for LAN discovery. Set `NSBluetoothAlwaysUsageDescription` for Bluetooth or automatic mode. The Rust LAN adapter sends multicast directly, which can require Apple's multicast entitlement on iOS. The peer Wi-Fi adapter uses system Bonjour. See Apple's [local network privacy guidance](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy) and [networking API overview](https://developer.apple.com/documentation/technotes/tn3151-choosing-the-right-networking-api).

```swift
import OpenProx

// Host. Keep the service and device alive while accepting sessions.
let device = try Nearby(directory: privateDirectory)
let service = try await device.advertise("classroom", via: .peerToPeer)
let invitation = try service.invite()
// Present the invitation to the intended user before awaiting the connection.
let session = try await service.accept()
let command = try await session.recv()
```

On the client, call `try await device.pair(invitation, via: .peerToPeer)` or `try await device.connect("classroom", via: .peerToPeer)`. Use `.bluetooth` at both ends for BLE. Call `close()` on sessions and services when finished. Closing the service also ends its direct paths.

### Java or Kotlin on Android

The [Android library](../bindings/android/build.gradle.kts) targets API 29 and later. Install Android SDK 36, an NDK, CMake, a compatible Gradle installation, JDK 17 and cargo-ndk. Set `ANDROID_HOME` and `ANDROID_NDK_HOME` to their installation paths. Run the build from the repository root.

```sh
rustup target add aarch64-linux-android x86_64-linux-android
sh bindings/android/build.sh
```

The script builds the native dependencies and assembles an AAR under `bindings/android/build/outputs/aar`. Include the AAR in the application. The [manifest](../bindings/android/src/main/AndroidManifest.xml) declares the radio permissions. Request the applicable runtime permissions before calling the API. On Android 12 and later, Bluetooth requires connect permission plus scan permission for the client or advertise permission for the host. Android 13 and later uses nearby Wi-Fi devices permission for Wi-Fi Aware. Earlier versions may require precise location. The declarations assume the app does not derive physical location from scan results. Check Android's [Bluetooth permissions](https://developer.android.com/develop/connectivity/bluetooth/bt-permissions) and [Wi-Fi Aware requirements](https://developer.android.com/develop/connectivity/wifi/wifi-aware) for the target SDK.

Run blocking calls on a worker thread. The host uses `nearby.advertise("classroom", mode)`, presents `service.invite()` privately and calls `service.accept()`. A client can send a command as follows.

```java
import org.openprox.Nearby;
import org.openprox.OpenProx;

// Inside a worker method with an application Context and an invitation.
try (OpenProx device = new OpenProx(new java.io.File(context.getFilesDir(), "openprox"))) {
    Nearby nearby = new Nearby(context, device);
    try (OpenProx.Session session = nearby.pair(invitation, Nearby.Transport.BLUETOOTH)) {
        session.send(command);
        byte[] acknowledgement = session.recv();
    }
}
```

Use `nearby.connect("classroom", mode)` for later sessions. Keep services and sessions open while exchanging data. Both mobile APIs support messages, datagrams and independent send and receive streams. An empty stream read indicates end of stream.

## Direct link specification

The [base protocol](../README.md#wire-specification) defines the service name, keys, invitation and authorization exchange. A direct link supplies one bidirectional path between two peers. Each direction carries complete QUIC packets of 1 to 1,200 bytes. Packet loss is permitted. Each peer maintains an independent packet queue for each remote device.

Every method uses the same 16-byte discovery identifier. Concatenate the 32 raw bytes of the host public key with the ASCII service name, compute SHA-256 and retain the first 16 bytes. The identifier is public, stable and linkable. Anyone can copy it. The client verifies the host key during the QUIC handshake before disclosing the token.

### Bluetooth Low Energy

The host advertises the primary service below. A client discovers that service and reads its identifier through the Generic Attribute Profile (GATT), the Bluetooth interface for reading and writing named values.

| GATT object | UUID | Operations |
| --- | --- | --- |
| Service | `d1775ac0-b855-4ea7-b48e-237d631e9a01` | Advertise and discover |
| Identifier | `d1775ac0-b855-4ea7-b48e-237d631e9a02` | Read the 16 raw identifier bytes |
| Data | `d1775ac0-b855-4ea7-b48e-237d631e9a03` | Read and write with response |

1. The client checks the identifier. On a match it writes a single byte to Data. Its unsigned value, from 20 through 180, sets the maximum size of each subsequent GATT value, including the one-byte fragment header. It must fit an unfragmented ATT write. This operation starts a fresh link for that central.
2. The client sends one fragment per write and reads one fragment per read. Serialize operations and use offset zero. A read returning a single zero byte means that no packet is waiting. Only the client initiates reads and writes, so it continues reading when it has nothing to send.
3. Each fragment contains a header followed by at least one payload byte. Header bit 7 marks the first fragment. Bit 6 marks the last. Bits 0–5 hold a sequence number starting at zero per packet and increasing by one. A single-fragment packet has header `c0` in hexadecimal.
4. Concatenate payloads in order. Discard an incomplete packet on a fresh start. Reject missing starts, sequence gaps, values above the negotiated limit and reassembled packets larger than 1,200 bytes. Deliver a packet to QUIC only after its final fragment.

For a 20-byte limit, a 40-byte packet takes three values. Their hexadecimal headers are `80`, `01` and `42`, with 19, 19 and 2 bytes of payload respectively. The host keeps separate fragment state for every client.

### Apple peer-to-peer Wi-Fi

The host registers a Bonjour service of type `_opx-link._udp` with instance name `opx-` followed by the 32 lowercase hexadecimal digits of the identifier. Both peers enable `includePeerToPeer` on Network.framework UDP parameters. The client browses for the matching instance and connects to the returned service endpoint. One UDP datagram carries one packet. The OS selects the interface and can use an existing network when available.

### Android Wi-Fi Aware

The publisher and subscriber use service name `opx-` followed by the same 32 lowercase hexadecimal digits. The subscriber sends the single byte `01` through the discovery session. The publisher requests a network for that peer and replies with `01`. The subscriber then requests the corresponding network. Each side binds a UDP socket to that network and uses the peer's scoped IPv6 address and port 49872. Each datagram carries one packet. The discovery exchange is public. OpenProx authenticates and encrypts the session over this path.

### Path upgrade extension

An upgrade adds a packet path to a live session. It does not create a second application session. The original QUIC connection continues to provide message ordering, retransmission, stream state and application datagrams. The new path carries the original encrypted packets inside QUIC datagrams on an independently authenticated connection.

1. The client establishes a second QUIC connection using the same host key, client key and application protocol. It opens bidirectional stream 0 and writes the service name length, service name, mode byte `02` and a 32-byte session identifier. The length and name use the [base encoding](../README.md#4-authorizing-access-to-a-service).
2. Both peers derive the identifier from the **original** connection using the TLS exporter, with label `EXPORTER-OpenProx-path-v1`, the ASCII service name as context and a 32-byte output. The identifier stays inside authenticated connections. The host requires a matching live session, the same authenticated client key and current service authorization. On success it replies `00` on stream 0. Any other response, connection failure or timeout abandons the candidate.
3. The client sends three QUIC datagrams in sequence. Each contains 1,024 repetitions of a single byte, first `00`, then `01`, then `02`. The host echoes each one. The client waits for the matching echo before sending the next.
4. If the client selects the path, it sends `01` on stream 0. The host replies `01`. Both peers can now forward packets. The client periodically writes `03` on this stream and the host echoes it. The stream is reserved for these checks. Closing the candidate removes this path.
5. Each forwarded datagram begins with a four-byte big-endian packet sequence number and a one-byte fragment flag. Each direction starts at sequence 1 and increments once per original packet modulo 2³². A packet of at most 1,080 bytes uses flag `00`. A longer packet uses two datagrams with the same number. Flag `01` carries the first 1,080 bytes and flag `02` carries the remaining 1 to 1,080 bytes. Discard incomplete or mismatched pairs. Pass the reassembled bytes to the original QUIC connection as one received packet.

The reference implementation keeps a bounded queue of 64 outgoing packets per selected path. It drops packets when this queue is full. QUIC retransmits reliable data. At most one upgrade is selected at a time. If a later upgrade replaces it, the original connection remains the fallback.

### Operational limits

The Rust adapter uses a 32-packet queue per direction. A full incoming queue drops the incoming packet. The direct profile disables path MTU probing, requests a 60-second idle timeout and uses ten-second keepalives. The Rust BLE host supports one advertised service per process and up to eight client links. The Android Wi-Fi Aware publisher has one active data path at a time. Background execution, radio coexistence and access permissions depend on the OS. A public identifier cannot establish physical distance or prevent discovery interference.

### Verification

Run `cargo test --locked --workspace --all-features` on a supported development host. The direct tests transfer data without opening IP sockets and exercise both 20-byte and 180-byte GATT values. After building the Bluetooth-enabled native library on macOS, run `sh bindings/tests/mobile.sh` with a JDK and Xcode. This test connects a Swift host to a Java client through pipes that simulate Bluetooth values.

Run `cargo test --locked --test upgrade -- --include-ignored` with multicast available to include the automatic LAN upgrade case. The tests use simulated radio links and exercise a continuous 1 MiB stream, failed probes, revocation and recovery after silent packet loss. Run `python3 bindings/tests/upgrade.py` against the release native library to check mobile bridge cancellation and path reporting.

For an over-the-air check, use two physical devices with no common access point. Select one explicit radio on both ends to exclude fallback. Pair, exchange a command and acknowledgment, reconnect by name after a restart, then revoke the client and confirm the next connection fails. Repeat with each device as host where the hardware supports both roles. Record the device models, OS versions, transport, time to first connection and subsequent round trips separately.
