# Routerless connections

Two devices can establish an OpenProx session without joining the same Wi-Fi network. They need one connection method in common and permission from both operating systems to use it. The application still calls `advertise`, `pair` and `connect`. An invitation identifies the service and authorizes initial access. It contains no radio address, network password or IP address.

## Choosing a connection method

| Devices | Direct path | Application interface |
| --- | --- | --- |
| iPhone, iPad or Mac with another Apple device | Peer-to-peer Wi-Fi through Network.framework | Swift `.peerToPeer` |
| Two Android devices with Wi-Fi Aware available | Wi-Fi Aware data path | Java or Kotlin `Nearby.Transport.WIFI_AWARE` |
| Android, iOS, macOS, Windows or Linux with compatible Bluetooth hardware | Bluetooth Low Energy (BLE) | Bluetooth mode in both applications |
| Devices already on a reachable IPv4 network | UDP over the LAN | Default Rust and desktop APIs, Swift `.lan`, Android `LAN` |

For example, an Android phone can use Bluetooth to control a Mac. An iPhone and a Mac can use Apple peer-to-peer Wi-Fi for a higher-bandwidth connection. Apple peer-to-peer Wi-Fi and Android Wi-Fi Aware use different discovery procedures here. Bluetooth is the common routerless path between the two implementations.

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

Automatic mode is opt-in because scanning and advertising can trigger operating system permission prompts. The host offers the same service over the available methods. All paths share one invitation and one authorization record for each client.

| Client | Order of attempts |
| --- | --- |
| Rust `Transport::Auto` and desktop bindings | LAN discovery, then BLE if the LAN is unavailable |
| Swift `.automatic` | Apple peer Wi-Fi discovery for up to four seconds, then the Rust automatic policy |
| Android `AUTO` | Wi-Fi Aware and then BLE, allowing five seconds for each path, then LAN discovery |

The client selects a path before submitting the token. A denial ends the attempt. Changing paths requires a new session. Applications can reconnect by name using the saved keys. Rust and the desktop bindings also provide `follow` for repeated attempts after disconnection. No path migrates an open stream or replays application messages.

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

### Operational limits

The Rust adapter uses a 32-packet queue per direction. A full incoming queue drops the incoming packet. The direct profile disables path MTU probing, requests a 60-second idle timeout and uses ten-second keepalives. The Rust BLE host supports one advertised service per process and up to eight client links. The Android Wi-Fi Aware publisher has one active data path at a time. Background execution, radio coexistence and access permissions depend on the OS. A public identifier cannot establish physical distance or prevent discovery interference.

### Verification

Run `cargo test --locked --workspace --all-features` on a supported development host. The direct tests transfer data without opening IP sockets and exercise both 20-byte and 180-byte GATT values. After building the Bluetooth-enabled native library on macOS, run `sh bindings/tests/mobile.sh` with a JDK and Xcode. This test connects a Swift host to a Java client through pipes that simulate Bluetooth values.

For an over-the-air check, use two physical devices with no common access point. Select one explicit radio on both ends to exclude fallback. Pair, exchange a command and acknowledgment, reconnect by name after a restart, then revoke the client and confirm the next connection fails. Repeat with each device as host where the hardware supports both roles. Record the device models, OS versions, transport, time to first connection and subsequent round trips separately.
