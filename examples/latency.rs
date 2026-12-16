//! Sequential RTTs on one machine, excluding pairing and warm-up.
use std::{net::Ipv4Addr, time::Instant};

use anyhow::Result;
use openprox::Nearby;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Nearby::open(dir.path().join("host"))?;
    let client = Nearby::open(dir.path().join("client"))?;
    let service = host.listen("timing", Ipv4Addr::LOCALHOST, 0).await?;
    let invite = service.invite()?;
    let addr = service.local_addr()?;
    let start = Instant::now();
    let session = client.pair_at(&invite, addr).await?;
    let server = service.accept().await?;
    eprintln!(
        "Pairing took {:.2} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
    let mut samples = Vec::with_capacity(1000);
    for i in 0..1100u32 {
        let mut payload = [0u8; 64];
        payload[..4].copy_from_slice(&i.to_be_bytes());
        let start = Instant::now();
        session.send(payload).await?;
        server.send(server.recv().await?).await?;
        assert_eq!(session.recv().await?, payload[..]);
        if i >= 100 {
            samples.push(start.elapsed().as_nanos());
        }
    }
    samples.sort_unstable();
    println!("Loopback, 1000 sequential 64-byte echoes (100 warm-up)");
    for p in [50, 95, 99] {
        println!("p{p} {:.1} µs", samples[10 * p - 1] as f64 / 1000.0);
    }
    Ok(())
}
