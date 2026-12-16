# OpenProx

The Open Proximity Communication Protocol (OpenProx) lets applications on nearby devices discover one another, establish an encrypted connection and exchange data directly. The devices can communicate without internet access or a shared Wi-Fi router.

A local interaction often depends on a remote service. For example, a phone and a computer may both connect to a server that identifies the devices and forwards messages between them. An internet outage can then interrupt communication between two devices in the same room. A direct connection removes that dependency, but leaves applications responsible for finding the intended device and verifying its identity.

OpenProx defines a common procedure for these tasks. One application offers a named service. The other uses a private invitation to connect for the first time. After pairing, it can reconnect by name, even if the devices use a different network or radio.

Version 1 is experimental. In automatic mode, OpenProx can start a session over Bluetooth Low Energy and move it to peer-to-peer Wi-Fi while a transfer is in progress. The client verifies the new path and measures its round-trip time before switching. The application keeps the same session and open streams.

Both devices must support a common connection method. The built-in methods are Apple peer-to-peer Wi-Fi, Android Wi-Fi Aware, Bluetooth Low Energy and an existing IPv4 local area network (LAN). Applications opt into automatic mode because scanning and advertising may require operating system permissions. Calls with no transport argument use the LAN.

Applications can also use [Google Nearby Connections](docs/google-nearby.md) to establish the link. Google’s SDK discovers peers and can move traffic to a higher-bandwidth connection, such as a temporary Wi-Fi hotspot. OpenProx authenticates each peer, checks its access to the named service and carries messages, files and live streams over that link. Both applications must implement the OpenProx protocol.

[Usage guide](docs/usage.md) · [Routerless connections](docs/routerless.md) · [Rust implementation](src/lib.rs) · [Language bindings](bindings/README.md) · [MIT license](LICENSE)

## How a session works

The **host** offers a service and the **client** initiates a connection to it. A **session** is the authorized connection over which both applications can send and receive data.

Consider a presentation application that offers a service called `classroom`. A controller needs to find the presentation application and obtain permission to send commands. Each device has a pair of cryptographic keys. It shares its public key as an identifier and uses its private key to prove that the identifier belongs to it.

1. **Pairing begins with an invitation.** The presentation application creates a single-use invitation. The user transfers it privately to the controller, for example by scanning a QR code. The invitation contains the service name, the host’s public key and a one-time secret called a token.
2. **Discovery locates the host.** The controller uses information from the invitation to recognize the host’s announcement. On a LAN it learns the host’s address and port. Over Bluetooth it identifies the radio service that carries the connection.
3. **Authentication verifies each device.** The applications establish an encrypted connection. Each proves that it holds the private key corresponding to its public key. The controller checks that the host’s public key matches the invitation before sending the token.
4. **Authorization grants access to the service.** The host checks the token and records the controller’s public key. Once the host confirms access, the controller saves the host’s key. The session is ready for application data.

On subsequent connections, the controller already knows the host’s public key, and the host has a record of the controller’s permission. The controller can repeat discovery and authentication even if the host has changed addresses. The host checks its authorization record instead of asking for another invitation.

```rust
// After pairing, the controller only needs the service name.
let session = device.connect("classroom").await?;
session.send(b"next slide").await?;
```

The applications define what `next slide` means. OpenProx delivers the bytes. An application that needs confirmation that the slide advanced must arrange for the receiver to acknowledge the action.

## Choosing how to send data

OpenProx uses [QUIC](https://www.rfc-editor.org/rfc/rfc9000.html), an encrypted transport protocol. On IP networks, the User Datagram Protocol (UDP) carries QUIC packets. On Bluetooth, OpenProx divides each packet into smaller pieces and reassembles it at the receiver. QUIC can carry several independent byte streams over one connection. It also supports [datagrams](https://www.rfc-editor.org/rfc/rfc9221.html), individual updates that the transport sends without retransmitting lost data. Applications can use all three delivery methods below in the same session.

| Data | What the receiver gets | Example |
| --- | --- | --- |
| Message | A complete payload of up to 1 MiB. Messages arrive in order in each direction. | A command and its acknowledgment |
| Byte stream | An ordered sequence of bytes that the receiver can read as they arrive. Each stream runs in one direction. | A presentation file |
| Datagram | One independent update. Updates may be lost or arrive out of order. | The current position of a pointer |

If a packet containing part of a file is lost, the receiver can still process a complete command on another stream. For a moving pointer, the latest position may already have made an earlier update obsolete. Sending positions as datagrams avoids spending bandwidth on retries. All three forms of traffic share the available bandwidth.

## Wire specification

The following sections define the information two implementations must exchange to establish a session. [Reference implementation settings](#reference-implementation-settings) such as timeouts and buffer sizes are listed separately.

### 1. Device identity and invitations

Each device generates an Ed25519 key pair using a cryptographically secure random source. Its identifier is the raw 32-byte public key. The device retains the same key pair across restarts so that peers can recognize it.

The host chooses a service name consisting of 1 to 48 lowercase ASCII letters, digits or hyphens. Names are compared byte for byte. A client associates each name with one host key. Two clients can therefore use `classroom` to refer to different hosts. A host can authorize several clients for the same service.

To invite a client, the host generates a random 16-byte token and constructs a string with four fields separated by periods.

```text
opx1.<service>.<base64url(host_public_key)>.<base64url(token)>
```

The first field identifies the invitation format. The second is the service name in plain text. The final two fields use URL-safe Base64 encoding without trailing `=` padding. The same encoding applies to the discovery identifier below.

The following example uses the public key from [RFC 8032, test 1](https://www.rfc-editor.org/rfc/rfc8032#section-7.1) and the bytes `00` through `0f` as a test token. Use these values only to test an implementation.

```text
opx1.classroom.11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo.AAECAwQFBgcICQoLDA0ODw
```

The token expires after 120 seconds, measured by the host’s monotonic clock. Issuing a new invitation or restarting the service invalidates the previous token. The host must consume a valid token in a single atomic operation so that two clients cannot redeem it concurrently. Expiration does not revoke access already granted.

If a client has saved a different host key for the requested service, it must reject the invitation. Replacing that association requires the user to explicitly remove it first.

### 2. Finding the host

Discovery depends on the available connection method. The following procedure applies to a LAN. The [direct link specification](docs/routerless.md) covers the built-in radios. The [Nearby Connections profile](docs/google-nearby.md) specifies how to discover a service and exchange packets through Google’s SDK. All paths use the same identity, invitation, authentication and authorization rules.

#### LAN discovery

The invitation tells the client which host to trust. To send packets to that host, the client also needs its current IP address and UDP port. Discovery is the process of finding those two values.

OpenProx uses two existing standards to obtain that information. [Multicast DNS (mDNS)](https://www.rfc-editor.org/rfc/rfc6762) lets the client send a query to devices on the local network, where the host can answer directly. [DNS-Based Service Discovery (DNS-SD)](https://www.rfc-editor.org/rfc/rfc6763) defines the records that describe each available service.

#### Identifying the relevant announcement

The client queries the local network for `_openprox._udp.local.`, the DNS service type shared by all OpenProx hosts. Several hosts may answer. How does the client recognize the announcement for `classroom`?

Both peers independently calculate the same **discovery identifier** from the host’s public key and the service name. The host publishes this identifier in its announcement. The client calculates the value it expects from the invitation or its saved pairing record.

1. Append the ASCII bytes of the service name to the raw 32-byte public key, with no separator.
2. Compute the SHA-256 hash of those bytes and take the first 16 bytes of the result.
3. Encode those 16 bytes using unpadded URL-safe Base64.

For the example invitation, the result is `SZVYW4opGZfJqQ9f2gjqMA`. The host must include two entries in its DNS text record. The `v` entry gives the protocol version as the ASCII digit `1`. The `id` entry gives the discovery identifier. The invitation token must remain private and must never appear in a DNS record.

#### From an announcement to an address

The following table shows the four DNS records that describe one running instance of `classroom`. A discovery library may return them together. The rows describe how the client interprets the records, independent of the order in which they arrive.

| DNS record | Question it answers | Example result |
| --- | --- | --- |
| Pointer (`PTR`) | Which instances advertise `_openprox._udp.local.`? | One instance is `opx-47381-SZVYW4op._openprox._udp.local.` |
| Text (`TXT`) | Does this instance advertise the expected protocol version and discovery identifier? | `v=1` and `id=SZVYW4opGZfJqQ9f2gjqMA` |
| Service (`SRV`) | Which computer and UDP port serve this instance? | Hostname `opx-47381.local.`, port `47381` |
| IPv4 address (`A`) | What is the IPv4 address of that computer? | `192.168.1.24` |

The client looks up the `TXT` and `SRV` records under the instance name returned by `PTR`. It must ignore instances whose `TXT` record lacks either required entry, whose version or identifier differs, or whose port is zero. The instance name is an arbitrary label. Even if it appears to contain a port or part of an identifier, the client must read those values from the corresponding records.

The client then looks up the `A` records for the hostname in `SRV` and combines each address with the advertised port. In this example, the client can now attempt a connection to **`192.168.1.24:47381`**.

Anyone on the network can copy a public announcement. A match tells the client where to attempt a connection. The next step verifies who answered. An application that already knows the address and port may skip discovery and proceed directly to the same verification step.

### 3. Authenticating the connection

The client opens a QUIC version 1 connection over the selected path. QUIC uses [Transport Layer Security (TLS) 1.3](https://www.rfc-editor.org/rfc/rfc9001.html) to secure the connection. During the opening exchange, called the handshake, the peers agree on the application protocol, establish encryption keys and prove possession of their respective private keys.

| Handshake parameter | Required value | Purpose |
| --- | --- | --- |
| Application-Layer Protocol Negotiation (ALPN) | `openprox/1` | Confirms that both peers speak the same version of OpenProx |
| Server Name Indication (SNI) | `openprox.local` | Supplies a fixed server name to TLS. The client has already located the host and performs no DNS lookup for this name. |
| Authentication | [Raw public keys](https://www.rfc-editor.org/rfc/rfc7250) with Ed25519 signatures on both sides | Allows each peer to verify the other’s key directly, without a certificate authority |
| Early application data (0-RTT) | Disabled | Prevents a peer from sending application data before the handshake completes |

TLS carries each public key in the standard [SubjectPublicKeyInfo encoding](https://www.rfc-editor.org/rfc/rfc8410). For Ed25519, the encoded value consists of the following 12 bytes followed by the device’s 32-byte public key.

```text
30 2a 30 05 06 03 2b 65 70 03 21 00
```

During the handshake, each peer signs a record of the exchange with its private key. The other peer must verify this signature in the TLS `CertificateVerify` message. The client must also check that the host key matches the key in the invitation or its saved record. A mismatch ends the connection before the client sends a token.

At this point, the host knows which key the client controls. It still needs to determine whether that key has permission to use the requested service.

### 4. Authorizing access to a service

The client opens QUIC stream 0, the first stream on which both peers can write. Both peers use this stream for the access request, the host’s decision and subsequent ordered messages. The client sends the following fields in sequence, without padding.

| Field | Size | Meaning |
| --- | --- | --- |
| Name length | 1 byte | Number of bytes in the service name, from 1 to 48 |
| Service name | As specified by the preceding byte | Exact ASCII name requested by the client |
| Mode | 1 byte | `0` requests access using an existing authorization. `1` presents an invitation. |
| Token | 16 bytes in mode `1`, absent in mode `0` | The decoded token from the invitation |

The optional [path upgrade extension](docs/routerless.md) reserves mode `2` for attaching a second connection to an existing session. Its request carries a 32-byte value derived from that session in place of an invitation. Implementations without this extension reject mode `2`. The original session remains usable.

The host rejects requests for a different service or an unknown mode. For modes `0` and `1`, it applies the following rules in order.

1. If the client presents a current token, the host consumes it and records the authenticated client key as authorized for this service. The host consumes the token even if the client already has access.
2. Otherwise, the host grants access only if the authenticated client key is already authorized for the service. This allows a client to retry if the host consumed the token but the connection failed before the reply arrived.

The host returns a single byte. A value of `0` grants access. A value of `1` denies access and ends the session. The client must treat any other value or an incomplete reply as a failure. The client saves the host key only after receiving a grant. Neither application may receive peer data before authorization succeeds.

### 5. Exchanging application data

During connection setup, both peers must enable QUIC datagrams and allow the other peer to open at least one unidirectional stream. Stream 0 remains the only two-way stream used by OpenProx.

**Messages.** Each direction of stream 0 now carries a sequence of messages. The sender writes a four-byte unsigned length followed by that many payload bytes. The length is in big-endian order, with the most significant byte first, and excludes the length field itself. Zero is valid. The receiver must reject any length above 1,048,576 before allocating space for the payload. A malformed message ends message reception in that direction.

**Byte streams.** Either peer can open a separate one-way QUIC stream. Every byte belongs to the application. The sender marks the end of the stream with QUIC’s `FIN` flag. QUIC limits the amount of outstanding data so that a fast sender can wait for the receiver to catch up.

**Datagrams.** Each QUIC datagram contains one application payload. Its size must fit both the 1,100-byte OpenProx limit and the current QUIC path limit. Applications that need to discard late updates can include a sequence number in the payload.

#### Example exchange

A previously paired controller requests access to `classroom`, sends `next slide` and receives `ok`. The table shows the bytes on stream 0 before encryption. Each pair of hexadecimal digits represents one byte.

| Direction | Bytes | Interpretation |
| --- | --- | --- |
| Client → host | `09 63 6c 61 73 73 72 6f 6f 6d 00` | `09` specifies nine bytes for `classroom`. The final `00` selects mode 0, so no token follows. |
| Host → client | `00` | The host grants access. |
| Client → host | `00 00 00 0a 6e 65 78 74 20 73 6c 69 64 65` | The four-byte length is 10, followed by the ten bytes of `next slide`. |
| Host → client | `00 00 00 02 6f 6b` | The four-byte length is 2, followed by `ok`. |

The first host reply is part of OpenProx. The second is an acknowledgment defined by the presentation application.

## Security and recovery

**First contact.** The invitation establishes the client’s initial trust in the host. Anyone who obtains the token can attempt to redeem it first. Anyone who can replace the entire invitation can direct a new client to a different host. Transfer the invitation over a private channel whose source the user can verify. Version 1 has no separate step for comparing keys by hand.

**Discovery privacy.** The announcement omits the full host key and service name. Its identifier is stable, so a local observer can recognize repeated announcements from the same service. An observer who knows the public key can also calculate identifiers for likely service names and compare them with the announcement.

**Network boundaries.** A local address cannot establish physical proximity. A virtual private network or a bridge can connect devices in different locations. Conversely, a Wi-Fi access point can block communication between devices in the same room. Supplying an explicit address helps when multicast is unavailable, but the network must still permit direct UDP traffic.

**Revocation.** The host can revoke a client’s permission for one service. The client can independently forget the saved host key. Both operations affect future connections. Applications must close active sessions separately. If a private key is compromised, peers that trusted it must remove the corresponding authorization or saved key.

**Changing paths.** A successful path upgrade preserves the original QUIC connection. Its packet numbers, stream offsets and encryption state continue across the switch. If the additional path fails, the peers resume sending on the original path when it is still available. Reliable traffic can pause during detection and retransmission. Datagrams in flight can be lost.

**Interrupted sessions.** A new session does not replay previous messages. If a connection fails after a command arrives but before the acknowledgment returns, the sender cannot tell whether the receiver acted on it. For commands that must take effect only once, include a unique request identifier and have the receiver recognize duplicates before applying the command again.

## Reference implementation settings

The [Rust implementation](src/lib.rs) uses [Quinn](https://docs.rs/quinn/latest/quinn/) for QUIC. The following settings describe its default LAN behavior. The [direct link settings](docs/routerless.md) account for smaller frames and longer round trips. Other implementations can choose different operational limits while preserving the wire format.

| Component | Rust behavior |
| --- | --- |
| Discovery | Waits up to five seconds for a matching announcement. Tries up to eight addresses from that answer concurrently and sends the access request over the first authenticated connection. |
| Interfaces | Listens on all IPv4 interfaces by default. Discovery accepts private and link-local IPv4 addresses. Explicit addresses may also use loopback for local tests. |
| Connection setup | Allows up to 32 pending connection tasks. The host allows five seconds for the handshake and another five seconds for service authorization. It issues no TLS session resumption tickets. |
| Data transfer | Gives stream 0 higher scheduling priority than file streams. Allows 16 incoming one-way streams at a time and reserves up to 16 KiB for queued outgoing datagrams. |
| Connection loss | Requests a ten-second idle timeout and a three-second keepalive interval. When the application polls `follow`, it waits for the current session to close, then discovers the service again. Retry delays double from 100 ms up to three seconds. Access denial or a missing host key stops retries. |
| Key storage | Stores the private key in PKCS#8 format and peer keys in separate binary files. New Unix directories use mode `0700` and files use `0600`. Existing permissions remain unchanged. The directory must support hard links. |

The protocol has not undergone an independent security audit. The language bindings share the Rust core, so successful communication between them does not establish interoperability with an independently written implementation.

## Evaluation

The [latency benchmark](examples/latency.rs) measures how long a 64-byte message takes to reach the receiver and return to the sender. It verifies each reply, discards 100 warm-up exchanges and measures 1,000 sequential round trips. Pairing is timed separately. Both peers run on one machine using the loopback interface and a single-threaded Tokio runtime.

One optimized build on an Apple M4 Pro running macOS 27.2 and Rust 1.97.1 produced the following results.

| Measurement | Time |
| --- | ---: |
| First pairing at a known address | 13.74 ms |
| Median round trip | 55.9 µs |
| 95th percentile round trip | 105.5 µs |
| 99th percentile round trip | 116.2 µs |

These results measure local processing and loopback transport. They exclude discovery and the time packets spend on a physical network. Latency between physical devices over Wi-Fi or Bluetooth remains unmeasured.

In a separate test on the same Mac, two processes discovered each other using mDNS, paired and reconnected. The receiver verified a 3 MiB stream and eight 640-byte datagrams against the original bytes. Delivery of all eight datagrams in this test does not imply a delivery guarantee.

To run the automated tests, the multicast discovery test and the benchmark, use the following commands from the repository root. The second command requires an active interface that permits multicast.

```sh
cargo test
cargo test --test peers discover_and_reconnect_by_name -- --ignored
cargo run --release --example latency
```
