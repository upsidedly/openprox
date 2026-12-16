# Using OpenProx

The examples use the LAN by default. For devices without a shared network, see [routerless connections](routerless.md) for the Bluetooth terminal example, radio requirements and mobile APIs.

## LAN demonstration

Use a recent stable Rust toolchain and a native C compiler for AWS-LC. Cargo needs access to dependencies for the first build unless cached. Run the following from the project root, keeping each device’s private directory separate.

```sh
cargo build --examples
```

On the laptop, or in terminal A, start a service.

```sh
cargo run --example nearby -- .openprox/desk host classroom ping
```

On the second device or in terminal B, start the guest. Paste the invitation from A at the prompt within two minutes. Treat it like a password. The example uses normal terminal echo.

```sh
cargo run --example nearby -- .openprox/phone pair classroom ping
```

The guest checks the returned bytes and prints the echo time. Leave the host running. Now reconnect using only the service name.

```sh
cargo run --example nearby -- .openprox/phone connect classroom ping
```

Replace `connect` with `follow` for a continuous one-second ping. Stop and restart the host with its original directory. The guest can discover the new port and reconnect with its existing key. Stop with Ctrl-C.

**If multicast is blocked**, prefix both commands with `OPENPROX_ADDR=127.0.0.1:47381` for a local test. On two devices use the host’s actual private IPv4 address and an available UDP port on both ends. This mode skips discovery and retains authentication. Allow local network access if prompted. If the network also blocks peer UDP, use a direct radio link. The fixed-address demo supports `pair` and `connect`. The Rust API also has `follow_at`.

### Move bytes

After pairing, stop the ping host. Run these commands in separate terminals, receiver first. The receiver writes one stream to stdout. Choose an unused output path. The sender checks the byte count acknowledged after the receiver flushes its output.

```sh
cargo run --example nearby -- .openprox/desk host classroom stream > received.pdf
cargo run --example nearby -- .openprox/phone connect classroom stream < slides.pdf
```

For a live producer, replace `stream` with `live` on both ends. The adapter reads up to 640 bytes, prepends a sequence number and sends a datagram. Use a paced source. For example, 16 kHz mono signed 16-bit PCM produces 640 bytes per 20 ms. The adapter skips late packets and can lose samples, including the tail. Production audio needs an agreed sample format or codec, frame alignment, a jitter buffer and loss handling. For game controllers, send complete state snapshots so a lost key-up event cannot leave a button stuck.

## Rust API

Add the local crate with `cargo add openprox --path /path/to/openprox` from a consuming Rust project. Use a Tokio runtime. Open the device once at startup.

```rust
use openprox::{Invitation, Nearby, Result, Session};

async fn desk() -> Result<()> {
    let device = Nearby::open(".openprox/desk")?;
    let classroom = device.advertise("classroom").await?;
    let invitation = classroom.invite()?.encode();
    // Present privately to the intended guest, for example in a QR code.
    eprintln!("{invitation}");
    let phone = classroom.accept().await?;
    while let Ok(command) = phone.recv().await {
        if command == b"next slide"[..] {
            // Apply the command here, then acknowledge it.
            phone.send(b"ok").await?;
        }
    }
    Ok(())
}

async fn first_contact(text: &str) -> Result<Session> {
    let phone = Nearby::open(".openprox/phone")?;
    let invitation: Invitation = text.parse()?;
    phone.pair(&invitation).await
}
```

Pairing returns a usable session immediately. On later launches call `connect`, or poll `follow` for successive sessions. For multiple guests, keep accepting and handle each session independently. Issue a fresh invitation per new guest.

| Application need | Send | Receive | Delivery |
| --- | --- | --- | --- |
| Slide command, acknowledgment | `send` | `recv` | Ordered, reliable, up to 1 MiB per message |
| File, sustained byte flow | `open_stream` | `accept_stream` | Independent, reliable, one way per stream |
| Live audio, current gamepad position | `send_datagram` | `recv_datagram` | Best effort, up to 1,100 bytes |

A stream becomes visible when its sender writes or finishes it. Call `finish()` after the last byte. Await an application acknowledgment before closing if delivery matters. Never execute arbitrary received text as a shell command.
