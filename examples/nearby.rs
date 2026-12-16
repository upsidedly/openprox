//! A small terminal adapter. Standard output is reserved for received bytes.
use std::{
    env,
    net::SocketAddr,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use openprox::{Invitation, Nearby, Session, Transport};
use tokio::io::{self, AsyncReadExt, AsyncWriteExt};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    let [_, directory, role, name, mode] = args.as_slice() else {
        bail!("usage: nearby DIRECTORY host|pair|connect NAME ping|stream|live");
    };
    if !matches!(mode.as_str(), "ping" | "stream" | "live") {
        bail!("mode must be ping, stream or live");
    }
    let transport = match env::var("OPENPROX_TRANSPORT").as_deref() {
        Err(env::VarError::NotPresent) | Ok("lan") => Transport::Lan,
        Ok("ble") => Transport::Bluetooth,
        Ok("auto") => Transport::Auto,
        _ => bail!("OPENPROX_TRANSPORT must be lan, ble or auto"),
    };
    if transport != Transport::Lan && env::var_os("OPENPROX_ADDR").is_some() {
        bail!("unset OPENPROX_ADDR when using Bluetooth or automatic discovery");
    }
    let device = Nearby::open(directory)?.with_transport(transport);
    let address: Option<SocketAddr> = env::var("OPENPROX_ADDR")
        .ok()
        .map(|s| s.parse())
        .transpose()?;
    match role.as_str() {
        "host" => {
            let service = match address {
                Some(SocketAddr::V4(a)) => device.listen(name, *a.ip(), a.port()).await?,
                Some(_) => bail!("IPv4 required"),
                None => device.advertise(name).await?,
            };
            let listener = match (service.local_addr(), service.has_bluetooth()) {
                (Ok(addr), false) => addr.to_string(),
                (Ok(addr), true) => format!("{addr} and Bluetooth LE"),
                (Err(openprox::Error::NoLan), true) => "Bluetooth LE".to_owned(),
                (Err(e), _) => return Err(e.into()),
            };
            eprintln!(
                "Listening on {listener}. Share privately within 120 s.\n{}",
                service.invite()?.encode()
            );
            loop {
                let session = service.accept().await?;
                if mode == "ping" {
                    tokio::spawn(async move {
                        if let Err(e) = receive(&session, "ping").await {
                            eprintln!("Disconnected ({e})");
                        }
                    });
                    continue;
                }
                if let Err(e) = receive(&session, mode).await {
                    eprintln!("Disconnected ({e})");
                }
                break;
            }
        }
        "pair" => {
            if mode != "ping" {
                bail!("pair in ping mode first, then connect with {mode}");
            }
            eprintln!("Paste the private invitation and press Enter");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let invite: Invitation = line.trim().parse()?;
            if invite.service() != name {
                bail!("service name mismatch");
            }
            let session = match address {
                Some(addr) => device.pair_at(&invite, addr).await?,
                None => device.pair(&invite).await?,
            };
            send(&session, mode).await?;
        }
        "connect" => {
            let session = match address {
                Some(addr) => device.connect_at(name, addr).await?,
                None => device.connect(name).await?,
            };
            send(&session, mode).await?;
        }
        "follow" if mode == "ping" && address.is_none() => {
            let mut sessions = std::pin::pin!(device.follow(name));
            while let Some(result) = sessions.next().await {
                let session = result?;
                let mut previous = None;
                loop {
                    let current = session.path();
                    if previous != Some(current) {
                        eprintln!("Connected over {}", current.as_str());
                        previous = Some(current);
                    }
                    if let Err(e) = ping(&session).await {
                        eprintln!("Reconnecting ({e})");
                        session.close();
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        _ => bail!("expected host, pair, connect or follow (discovery and ping only)"),
    }
    Ok(())
}

async fn ping(session: &Session) -> Result<()> {
    let start = Instant::now();
    session.send(b"next slide").await?;
    let reply = tokio::time::timeout(Duration::from_secs(3), session.recv()).await??;
    anyhow::ensure!(reply == b"next slide"[..], "unexpected echo");
    eprintln!("Echo in {:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}

async fn send(session: &Session, mode: &str) -> Result<()> {
    match mode {
        "ping" => ping(session).await?,
        "stream" => {
            let mut stream = session.open_stream().await?;
            let count = io::copy(&mut io::stdin(), &mut stream).await?;
            stream.finish()?;
            anyhow::ensure!(
                session.recv().await? == count.to_be_bytes()[..],
                "incomplete transfer"
            );
            eprintln!("Delivered {count} bytes");
        }
        _ => {
            let mut input = io::stdin();
            let mut buf = [0u8; 640];
            let mut seq = 0u32;
            loop {
                let n = input.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                let mut packet = seq.to_be_bytes().to_vec();
                packet.extend_from_slice(&buf[..n]);
                session.send_datagram(packet)?;
                seq = seq.wrapping_add(1);
            }
            session.send(b"end").await?;
            session.recv().await?;
        }
    }
    session.close();
    Ok(())
}

async fn receive(session: &Session, mode: &str) -> Result<()> {
    let mut output = io::stdout();
    match mode {
        "ping" => {
            while let Ok(message) = session.recv().await {
                eprintln!("{} bytes received", message.len());
                session.send(message).await?;
            }
        }
        "stream" => {
            let mut stream = session.accept_stream().await?;
            let count = io::copy(&mut stream, &mut output).await?;
            output.flush().await?;
            session.send(count.to_be_bytes()).await?;
            session.closed().await;
        }
        _ => {
            let mut next = 0;
            loop {
                tokio::select! {
                    packet = session.recv_datagram() => {
                        let packet = packet?;
                        let seq = u32::from_be_bytes(packet.get(..4).context("missing sequence")?.try_into()?);
                        if seq < next { continue; }
                        next = seq.wrapping_add(1);
                        output.write_all(&packet[4..]).await?;
                        output.flush().await?;
                    }
                    end = session.recv() => {
                        end?;
                        session.send(b"done").await?;
                        session.closed().await;
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}
