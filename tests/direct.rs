use anyhow::Result;
use openprox::{DirectLink, Error, MAX_DATAGRAM, MAX_PACKET, Nearby};
use std::{net::Ipv4Addr, time::Duration};
use tokio::time::timeout;

async fn pipe(a: &DirectLink, b: &DirectLink, limit: u8) {
    loop {
        if limit == 0 {
            tokio::select! {
                p=a.pull()=>b.push(&p.unwrap()).unwrap(),
                p=b.pull()=>a.push(&p.unwrap()).unwrap(),
            }
        } else {
            for (tx, rx) in [(a, b), (b, a)] {
                let value = tx.fragment(limit).unwrap();
                assert!(value.len() <= limit as usize);
                rx.ingest(&value).unwrap();
            }
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test]
async fn no_network_required() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let guest = Nearby::open(dir.path().join("guest"))?;
    let host = Nearby::open(dir.path().join("host"))?;
    let service = host.direct("room")?;
    assert!(matches!(service.local_addr(), Err(Error::NoLan)));
    let invite = service.invite()?;
    for limit in [0, 20, 180] {
        let a = guest.open_link()?;
        let b = service.open_link()?;
        let exchange = async {
            let client = if limit == 0 {
                a.pair(&invite).await?
            } else {
                a.connect("room").await?
            };
            let server = service.accept().await?;
            assert_eq!(server.peer(), guest.id());
            assert_eq!(client.peer(), host.id());
            client.send(b"test").await?;
            assert_eq!(server.recv().await?, b"test"[..]);
            server.send_datagram(vec![9; MAX_DATAGRAM])?;
            assert_eq!(client.recv_datagram().await?, vec![9; MAX_DATAGRAM]);
            let mut stream = client.open_stream().await?;
            let data = vec![7; 131072];
            stream.write_all(&data).await?;
            stream.finish()?;
            assert_eq!(
                server
                    .accept_stream()
                    .await?
                    .read_to_end(data.len())
                    .await?,
                data
            );
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            _=pipe(&a,&b,limit)=>unreachable!(),
            r=timeout(Duration::from_secs(10),exchange)=>r??,
        }
    }
    Ok(())
}

#[tokio::test]
async fn one_gate_across_lan_and_radio() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let guest = Nearby::open(dir.path().join("guest"))?;
    let stranger = Nearby::open(dir.path().join("other"))?;
    let host = Nearby::open(dir.path().join("host"))?;
    let service = host.listen("room", Ipv4Addr::LOCALHOST, 0).await?;
    let invite = service.invite()?;
    guest.pair_at(&invite, service.local_addr()?).await?;
    service.accept().await?;
    for device in [&stranger, &guest] {
        let a = device.open_link()?;
        let b = service.open_link()?;
        let check = async {
            if device.id() == stranger.id() {
                assert!(matches!(a.pair(&invite).await, Err(Error::Denied)));
            } else {
                a.connect("room").await?;
                service.accept().await?;
                host.revoke("room", &guest.id())?;
                assert!(matches!(a.connect("room").await, Err(Error::Denied)));
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            _=pipe(&a,&b,20)=>unreachable!(),
            r=timeout(Duration::from_secs(5),check)=>r??,
        }
    }
    Ok(())
}

#[tokio::test]
async fn invalid_input_and_shutdown() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Nearby::open(dir.path())?;
    let service = host.direct("room")?;
    let b = service.open_link()?;
    assert!(b.push(&[]).is_err());
    assert!(b.push(&[0; MAX_PACKET + 1]).is_err());
    assert!(b.fragment(19).is_err());
    assert!(b.fragment(181).is_err());
    assert!(b.ingest(&[1, 2]).is_err());
    b.ingest(&[128, 1])?;
    assert!(b.ingest(&[66, 3]).is_err());
    assert!(b.ingest(&[0; 181]).is_err());
    assert!(matches!(b.connect("room").await, Err(Error::WrongRole)));
    let (result, _) = tokio::join!(b.pull(), async { drop(service) });
    assert!(matches!(result, Err(Error::Closed)));
    Ok(())
}
