# OpenProx over Google Nearby Connections

Two applications can use Google Nearby Connections to find each other and establish a link without knowing an IP address or joining the same Wi-Fi network. For example, a phone can discover a laptop over Bluetooth. If both devices support a higher-bandwidth Wi-Fi connection, the SDK can move traffic to it while the applications continue using the same OpenProx session.

The SDK manages discovery, the underlying connection and bandwidth upgrades. OpenProx associates the connection with a named service, verifies the devices’ public keys and checks access to the service. It provides the same message, stream and datagram APIs as the [built-in transports](routerless.md). An application that only speaks Google Nearby Connections would also need to implement the OpenProx protocol to participate.

## Selecting a connection

Choose the same [strategy](https://developers.google.com/nearby/connections/strategies) on both devices. A strategy describes which devices can connect to each other. It does not select a radio.

| Strategy | Connections | Example |
| --- | --- | --- |
| Point-to-point | One pair | A phone sending audio to a laptop |
| Star | One host and several clients | A classroom display accepting input from students |
| Cluster | Each device can advertise and initiate connections | A group of devices exchanging state directly |

Each peer has its own authorization and encrypted session. Issue a distinct invitation to each new client. In a cluster, each application can advertise one service and discover other services in turn while retaining existing connections. The protocol does not forward messages through intermediate devices.

Google’s [medium support table](https://github.com/google/nearby/blob/a704de5678cef82d7f7bd37a962e1bb4dda294b4/connections/README.md) distinguishes discovery, initial connection and bandwidth upgrades. The SDK can use Bluetooth Classic, Bluetooth Low Energy (including supported advertising and data channel variants), Wi-Fi LAN, Wi-Fi Aware, Wi-Fi Direct, a Wi-Fi hotspot or WebRTC where implemented. A method available for upgrades may be unavailable for discovery. For example, two Android devices can first connect over Bluetooth and then switch to Wi-Fi Direct.

The SDK chooses from the intersection of both devices’ capabilities, permissions and policy. A local-only deployment should use a [built-in direct transport](routerless.md) if it must exclude network-assisted paths. WebRTC can involve external infrastructure, and the pinned Swift package disables WebRTC. Google Play services also [collects usage diagnostics](https://developers.google.com/nearby/connections/overview). The Google integration is optional and is separate from OpenProx automatic mode.

## Android

Build the [Android library](../bindings/android) with the optional source set enabled. The [Android build prerequisites](routerless.md) also apply. For an application using the standalone AAR, add `com.google.android.gms:play-services-nearby:19.5.1` to the app’s dependencies. An AAR by itself does not bundle that dependency.

```sh
sh bindings/android/build.sh -PopenproxNearby=true
```

Follow the [Android permission guide](https://developers.google.com/nearby/connections/android/get-started). The optional manifest adds coarse location through API 32 and local network access for API 37 and later. Request the required runtime permissions before advertising or discovering.

Create one [GoogleNearby](../bindings/android/src/nearby/java/org/openprox/GoogleNearby.java) per app. In this example, `device` is an open `OpenProx` and `showComparison` is an application function that displays the endpoint and digits and returns a `CompletionStage<Boolean>`. Complete it with true only when the user confirms that both devices display the same digits. Run the blocking service and session operations on worker threads.

```java
GoogleNearby radio = new GoogleNearby(context, device,
    Strategy.P2P_POINT_TO_POINT, this::showComparison, ConnectionType.BALANCED);

// Host
OpenProx.Service service = radio.advertise("classroom");
showPrivateInvitation(service.invite());
OpenProx.Session controller = service.accept();

// Client on the other device, using its own radio
OpenProx.Session display = radio.pair(scannedInvitation);
display.send(command);
```

Use `radio.connect("classroom")` on subsequent connections. Keep the provider and service alive while using the session. Close sessions, the service and the provider when finished. Use `onBandwidthChanged` to receive SDK quality updates. The [connection policy](https://developers.google.com/android/reference/com/google/android/gms/nearby/connection/ConnectionType) controls whether an upgrade can change the device’s Wi-Fi or Bluetooth state. `DISRUPTIVE` can interrupt internet access. `NON_DISRUPTIVE` leaves those settings alone.

## iOS

Set `OPENPROX_GOOGLE_NEARBY=1` in the environment that resolves the [Swift package](../bindings/Package.swift). Link the Rust library as described in the [Apple setup guide](routerless.md). The dependency is pinned to [Google’s Swift source](https://github.com/google/nearby/tree/a704de5678cef82d7f7bd37a962e1bb4dda294b4/connections/swift). The provider runs on the main actor. Its verification closure can await a user decision.

```swift
let radio = GoogleNearby(device, strategy: .pointToPoint) { endpoint, digits in
    await showComparison(endpoint, digits)
}

// Host
let service = try await radio.advertise("classroom")
showPrivateInvitation(try service.invite())
let controller = try await service.accept()

// Client on the other device
let display = try await radio.pair(scannedInvitation)
try await display.send(command)
```

Call `radio.connect("classroom")` to reconnect. Keep one provider alive and close it after closing the sessions and service. Use the `mediums` parameter to restrict the SDK to a subset of its supported media. The optional `enableBLEV2` and `enableWiFiAware` switches enable the corresponding SDK features. Enabling a feature still requires device and OS support.

Follow [Google’s iOS setup guide](https://developers.google.com/nearby/connections/swift/get-started) for privacy strings, runtime location authorization, Hotspot Configuration and Access Wi-Fi Information. The Bonjour service for this profile is `_4E1DC4122879._tcp`. The [SDK](https://github.com/google/nearby/blob/a704de5678cef82d7f7bd37a962e1bb4dda294b4/connections/implementation/mediums/utils.cc) derives the label from the first six SHA-256 bytes of the service ID, encoded as twelve uppercase hexadecimal digits. Its Wi-Fi Aware service name is `_8BF4B4B1DC39._tcp`. Wi-Fi Aware also requires the appropriate app entitlement and service declarations.

## C++ and desktop environments

[google_nearby.hpp](../bindings/cpp/google_nearby.hpp) uses Google’s [Nearby Connections C API](https://github.com/google/nearby/tree/a704de5678cef82d7f7bd37a962e1bb4dda294b4/connections/c). Include the Google source root and `bindings/cpp` on the compiler search path. Link the matching Nearby C library and OpenProx native library. A platform needs an implementation of at least one common medium. The C headers alone provide no radio support.

1. Construct `openprox::GoogleNearby radio(device, NC_STRATEGY_TYPE_P2P_POINT_TO_POINT)`. The device and any advertised service must outlive the provider.
2. Set `radio.on_code` to display the endpoint ID and digits. Call `radio.confirm(id, approved)` on the event loop after the user compares codes. Set `radio.on_ready` to receive the ID, an incoming flag and a shared pointer to the verified link.
3. On the host, create `device.advertise("classroom", openprox::transport::direct)`, pass that service to `radio.advertise(service)` and call `service.accept()` on a worker. On the client, call `radio.discover(invitation)`, then run `link->pair(invitation)` on a worker once ready. Use the saved service name and `link->connect(name)` for subsequent connections.
4. Call `radio.poll()` regularly on the event loop throughout discovery and transfer. It processes callbacks and drains queued packets. Set a deadline for discovery in the application and call `radio.stop_discovery()` on timeout. On an SDK error, destroy the provider and report the exception. `radio.on_medium` reports changes and `radio.upgrade(id)` requests a bandwidth upgrade.

## Packet format and independent implementations

1. Both devices use the Google service ID `org.openprox.link.v1`. The host advertises exactly 16 bytes of endpoint information. Compute SHA-256 over the raw 32-byte host public key followed by the UTF-8 service name and take the first 16 bytes. This is the binary form of the [OpenProx discovery identifier](../README.md). Never advertise the invitation or its token.
2. The client computes the same identifier from an invitation or a saved host key. It requests a connection to a matching endpoint and supplies the same 16 bytes as its connection context. The identifier is a public, linkable hint. An observer can copy it.
3. Both applications compare the verification codes supplied by the SDK before accepting the link. After acceptance, each side creates one OpenProx link for that endpoint. OpenProx then runs its normal authenticated QUIC handshake and service admission procedure.
4. Each Google `BYTES` payload carries exactly one OpenProx packet, 1 to 1,200 bytes long. Preserve binary data and packet boundaries. The adapters limit outstanding sends to 16 per peer. A lost packet is handled by QUIC according to the delivery method. The session path remains `nearby` across SDK bandwidth changes.
5. Close the link on disconnection. A later connection reuses the saved authorization. A broken link does not resume an interrupted file automatically.

Applications that already own the SDK endpoint can use the packet interface directly. Open a direct service on the host. Create a link on the service for incoming connections and on the device for outgoing ones. Forward packets in both directions concurrently. Pair or connect on the client link and accept on the host service.

| Binding | Local service mode | Discovery identifier | Endpoint link | Packet I/O |
| --- | --- | --- | --- | --- |
| Rust | `device.direct(name)` | `discovery_id` | `open_nearby_link()` | `pull`, `push` |
| C++ | `transport::direct` | `discovery_hint` | `open_nearby_link()` | `pull`, `push` |
| Python | `Transport.DIRECT` | `discovery_hint` | `open_nearby_link()` | `pull`, `push` |
| TypeScript | `Transport.Direct` | `discoveryHint` | `openNearbyLink()` | `pull`, `push` |
| Go | `openprox.Direct` | `DiscoveryHint` | `OpenNearbyLink()` | `Pull`, `Push` |

Python, TypeScript and Go require an application-supplied SDK endpoint. Rust also accepts a verified Nearby link as a candidate for `Session::try_upgrade`. It measures the candidate before moving traffic and authenticates the new connection against the existing session.

## Messages, streams and files

Use `send` for a discrete message, a stream for continuous data and a datagram for an update that can expire. The Swift and Java `sendFile` and `receiveFile` helpers reserve one reliable stream per file. The sender writes the file length as eight big-endian bytes followed by the exact contents and ends the stream. Both applications must agree which stream carries a file. Google file and stream payloads are rejected because they would bypass OpenProx framing.

The receiver chooses the output, supplies a maximum length and checks for truncation or excess bytes. Use a temporary destination and commit it only after the call succeeds. The progress callback reports bytes processed locally. An application that needs proof of receipt should send an acknowledgment after committing the file.

## Verification limits

The [mobile bridge test](../bindings/tests/MobileHost.swift) connects Swift and Java through pipes. The [C++ test](../bindings/tests/nearby.cpp) supplies simulated SDK callbacks using Google’s C headers. The [upgrade test](../bindings/tests/upgrade.py) checks pairing, reconnection and a live change of path using in-memory packet transports. These checks exercise the Rust protocol and bindings. Physical discovery, radio selection, throughput and interoperability across real SDK builds still require device testing.
