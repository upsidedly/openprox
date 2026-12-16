# OpenProx

The Open Proximity Communication Protocol (OpenProx) defines how applications discover and authenticate peers on a local network and exchange data over a direct connection. Its design separates a service’s identity from its network address. A client can reconnect to a previously authorized host after an address change, even when several hosts advertise the same service name.

During pairing, the client associates a service name with the host’s public key. On subsequent connections, the client uses multicast DNS to locate candidate addresses and verifies the host’s key during the TLS handshake. The host checks the client’s key against its authorization records for that service. Both peers can complete this exchange without contacting a central directory or relay.

This document specifies version 1 of the experimental IPv4 LAN profile. The profile uses QUIC to carry ordered messages, independent byte streams and unreliable datagrams. It requires direct UDP connectivity. In this context, proximity refers to network reachability and provides no evidence of physical distance.

The [Rust reference implementation](src/lib.rs) and its [TypeScript, Python, Go and C++ bindings](bindings/README.md) are available under the [MIT license](LICENSE). The [usage guide](docs/usage.md) covers setup, pairing and data transfer.

## Design

### Service identity and discovery

Service names are local to each client. Two clients can use the same name for different hosts. A single host can authorize multiple clients for one service and revoke each authorization independently. This arrangement requires no global name registry.

Discovery records supply candidate addresses. A forged record can disrupt discovery or direct a connection attempt to another host. The client rejects that host unless it proves possession of the private key corresponding to the [original invitation](#1-identity-and-invitation).

### Transport and delivery semantics

[QUIC](https://www.rfc-editor.org/rfc/rfc9000.html) orders bytes within each stream. When a packet carrying part of a file is lost, the receiver can still process a complete control message on a separate stream. Applications can use [QUIC DATAGRAM](https://www.rfc-editor.org/rfc/rfc9221.html) for time-sensitive updates whose value diminishes on retransmission. All streams and datagrams share congestion control and network capacity.

| Data type | Delivery semantics | Limit |
| --- | --- | --- |
| Message | Reliable and ordered within each direction | 1 MiB per message |
| Byte stream | Reliable and ordered within one unidirectional stream | Flow controlled |
| Datagram | Delivery and ordering are best effort | 1,100 bytes or the negotiated path limit, whichever is smaller |

The reference implementation uses [Quinn](https://docs.rs/quinn/latest/quinn/) for QUIC. It gives the message stream higher scheduling priority than bulk transfers and limits the outgoing datagram buffer to 16 KiB. These scheduling choices are independent of the wire format.

## Wire specification

The following rules define the v1 LAN profile. Integers are unsigned and big-endian. Fixed-length octet fields have no implicit padding. All base64 fields use the URL-safe alphabet without padding. A service name is 1–48 bytes of lowercase ASCII letters, digits or hyphens. Comparisons are exact. Give incompatible application protocols different names.

### 1. Identity and invitation

Generate an Ed25519 keypair with a cryptographic random source. The device identifier is its raw 32-byte public key. The host creates a random 16-byte bearer token, valid for 120 seconds on its monotonic clock. The invitation is four ASCII fields separated by literal periods.

```text
opx1.<service>.<base64url(host_public_key)>.<base64url(token)>
```

A new invitation replaces the outstanding token for that listener. A successful redemption consumes it atomically. A listener restart invalidates unused invitations. Existing authorizations persist. A guest must reject an invitation conflicting with a saved host pin until the user explicitly forgets that pin.

### 2. Rendezvous

Browse [DNS-SD](https://www.rfc-editor.org/rfc/rfc6763) over [mDNS](https://www.rfc-editor.org/rfc/rfc6762) for `_openprox._udp.local.`. Resolve the SRV port and IPv4 A addresses. The instance label is opaque. Require these TXT entries.

| Key | Value |
| --- | --- |
| `v` | ASCII `1` |
| `id` | base64url of the first 16 bytes of SHA-256 over the raw host public key followed by the service name bytes |

Consider only records matching the invitation or saved binding. Never put the token in DNS. Explicit addresses may replace this step. The reference dials private or link-local IPv4 and permits loopback for explicit testing. It races up to eight addresses from a matching answer and sends the credential only on the winning authenticated connection. Discovery times out after five seconds.

### 3. Transport authentication

Use QUIC v1 over UDP with [TLS 1.3 for QUIC](https://www.rfc-editor.org/rfc/rfc9001.html), ALPN `openprox/1` and SNI `openprox.local`. SNI is constant and requires no DNS lookup. Require mutual [raw public key authentication](https://www.rfc-editor.org/rfc/rfc7250) with Ed25519 signatures. The [SubjectPublicKeyInfo](https://www.rfc-editor.org/rfc/rfc8410) is precisely these 12 bytes followed by the 32-byte key.

```text
30 2a 30 05 06 03 2b 65 70 03 21 00
```

Both peers must validate the TLS CertificateVerify signature. The guest must match the host key against its pin or invitation before sending a token. The host uses the verified client key for authorization. Disable early application data. The reference issues no resumption tickets. Negotiate QUIC DATAGRAM and permit at least one client bidirectional stream and one unidirectional stream in each direction.

### 4. Service admission

The guest opens client bidirectional stream 0. No other bidirectional stream is used. The exchange takes place inside the authenticated transport.

```text
guest → host   name_len:u8 | name:[u8; name_len] | mode:u8 | token if mode=1
host  → guest  status:u8
```

Mode 0 requests access using remembered keys. Mode 1 appends the 16 raw token bytes. For a matching service, authorize a previously approved key or redeem a current token and persist the guest key for that service. Consume a valid token even when presented by an approved key. An approved key may retry after losing a pairing reply. An unknown key can never reuse a redeemed token. Reject unknown modes and mismatched names.

Status 0 grants access. Only then may the guest persist the host pin and either peer expose application data. Status 1 denies access and ends the session. Treat any other status, premature EOF or failed handshake as failure. The reference bounds admission to five seconds and processes up to 32 pending handshakes concurrently.

### 5. Application data

After status 0, reuse stream 0 in each direction for repeated `length:u32 | payload:[u8; length]` frames. Length counts payload bytes and may be zero. Reject lengths above 1,048,576 before allocating the frame. A malformed frame terminates that receive lane. Each unidirectional stream carries uninterpreted bytes from offset zero through FIN. Each QUIC datagram carries one opaque payload no larger than 1,100 bytes or the negotiated limit, whichever is smaller. Applications define types and sequencing.

This wire example shows plaintext inside QUIC for an already paired guest, excluding TLS and QUIC headers.

```text
guest hello    09 63 6c 61 73 73 72 6f 6f 6d 00
host grant     00
guest message  00 00 00 0a 6e 65 78 74 20 73 6c 69 64 65
host message   00 00 00 02 6f 6b
```

The command reads “next slide” and the reply reads “ok”. The terminal demo echoes the command instead.

## Trust and failure

- **First contact.** Anyone who sees an invitation can race the intended guest. Transfer it privately. Substitution on an untrusted channel can enroll the wrong host. This draft has no human comparison step.
- **Discovery privacy.** The lookup hint omits the clear name and key. It is stable and linkable. Observers with the key can guess service names. Forged answers can disrupt availability. They cannot satisfy a different Ed25519 pin.
- **Locality.** Private addressing is a routing filter. VPNs, routed private networks and bridges can extend reach. Reachability supplies no proof of physical presence. The listener binds all IPv4 interfaces by default. Use `listen` to select an interface.
- **Storage.** The reference stores a PKCS#8 private key and binary peer records. New Unix directories use mode 0700 and files use 0600. Existing permissions are left alone. Choose a private directory on a filesystem with hard-link support. Device compromise requires revoking that key on other devices.
- **Revocation.** The host calls `revoke(name, &guest_id)` to remove an authorization. The guest calls `forget(name)` to remove a pin. Close active sessions separately. Each guest directory pins one host per name. Each host can admit many guests.
- **Recovery.** The reference requests a 10-second idle timeout and a three-second keepalive interval. Polling `follow` waits for closure and re-resolves the service. Transient failures retry with exponential delay from 100 ms to three seconds. Denial or a missing pin ends the stream. A new session starts with empty application state. A lost acknowledgment leaves delivery uncertain. Use request IDs and deduplication for effects that must happen once.

This draft has no independent security audit or cross-implementation certification. Native mobile bindings, audio capture, Bluetooth and Wi-Fi Aware remain future work.

## Measurement

```sh
cargo test
cargo test --test peers discover_and_reconnect_by_name -- --ignored
cargo run --release --example latency
```

The first suite uses real QUIC sockets on loopback. The second requires multicast and a usable LAN interface. The benchmark times first pairing separately, warms the session with 100 exchanges, then reports p50, p95 and p99 for 1,000 sequential 64-byte request/echo pairs on one machine. Each reply is checked. The round trips exclude discovery, microphone buffering, transcription and display time.

**One release run on an Apple M4 Pro** with macOS 27.2 and Rust 1.97.1 measured 55.9 µs median, 105.5 µs p95 and 116.2 µs p99. First pairing by explicit loopback address took 13.74 ms. Both peers shared a single-threaded Tokio runtime. In a separate two-process check on the same Mac, the terminal adapter paired over mDNS, reconnected, transferred a 3 MiB stream and delivered eight paced 640-byte updates. The received bytes matched the input.

These measurements characterize the implementation on a single machine. They do not estimate latency between physical devices. A network evaluation should measure discovery time, session establishment, steady-state round-trip latency and recovery after interruption separately, both at idle and during a concurrent bulk transfer.
