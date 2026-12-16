use anyhow::Result;
use futures_util::StreamExt;
use openprox::{Error, Invitation, MAX_DATAGRAM, MAX_MESSAGE, Nearby, Service};
use std::{net::Ipv4Addr, time::Duration};
use tokio::time::timeout;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const NAME: &str = "classroom";

struct Room {
    dir: tempfile::TempDir,
    host: Nearby,
    guest: Nearby,
    service: Service,
}

impl Room {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let host = Nearby::open(dir.path().join("teacher"))?;
        let guest = Nearby::open(dir.path().join("phone"))?;
        let service = host.listen(NAME, LOCAL, 0).await?;
        Ok(Self {
            dir,
            host,
            guest,
            service,
        })
    }
}

#[tokio::test]
async fn ordered_messages_datagrams_and_concurrent_streams() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let room = Room::new().await?;
        let invite: Invitation = room.service.invite()?.encode().parse()?;
        let phone = room
            .guest
            .pair_at(&invite, room.service.local_addr()?)
            .await?;
        let laptop = room.service.accept().await?;
        assert_eq!(phone.peer(), room.host.id());
        assert_eq!(laptop.peer(), room.guest.id());
        assert_eq!(room.guest.paired_host(NAME)?, Some(invite.host()));
        assert!(matches!(
            phone.send(vec![0; MAX_MESSAGE + 1]).await,
            Err(Error::TooLarge)
        ));
        assert!(matches!(
            phone.send_datagram(vec![0; MAX_DATAGRAM + 1]),
            Err(Error::TooLarge)
        ));
        let mut stream = laptop.open_stream().await?;
        stream.write_all(b"start").await?;
        let mut incoming = phone.accept_stream().await?;
        phone.send([]).await?;
        phone.send(b"next").await?;
        phone.send(b"slide").await?;
        assert!(laptop.recv().await?.is_empty());
        assert_eq!(laptop.recv().await?, b"next"[..]);
        assert_eq!(laptop.recv().await?, b"slide"[..]);
        laptop.send_datagram(vec![42; MAX_DATAGRAM])?;
        assert_eq!(phone.recv_datagram().await?, vec![42; MAX_DATAGRAM]);
        let data = vec![7; MAX_MESSAGE];
        let (sent, read) = tokio::join!(laptop.send(&data), phone.recv());
        sent?;
        assert_eq!(read?, data);
        stream.write_all(b"end").await?;
        stream.finish()?;
        assert_eq!(incoming.read_to_end(8).await?, b"startend");
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn single_use_rotation_race_and_revocation() -> Result<()> {
    let room = Room::new().await?;
    let addr = room.service.local_addr()?;
    let old = room.service.invite()?;
    let valid = room.service.invite()?;
    let other = Nearby::open(room.dir.path().join("other"))?;
    assert!(matches!(
        other.pair_at(&old, addr).await,
        Err(Error::Denied)
    ));
    assert_eq!(other.paired_host(NAME)?, None);
    let (a, b) = tokio::join!(
        room.guest.pair_at(&valid, addr),
        other.pair_at(&valid, addr)
    );
    let (winner, loser) = match (a, b) {
        (Ok(_), Err(Error::Denied)) => (&room.guest, &other),
        (Err(Error::Denied), Ok(_)) => (&other, &room.guest),
        _ => panic!("exactly one guest must win"),
    };
    assert_eq!(room.service.accept().await?.peer(), winner.id());
    assert!(matches!(
        loser.pair_at(&valid, addr).await,
        Err(Error::Denied)
    ));
    room.host.revoke(NAME, &winner.id())?;
    assert!(matches!(
        winner.connect_at(NAME, addr).await,
        Err(Error::Denied)
    ));
    assert!(
        timeout(Duration::from_millis(80), room.service.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn pins_survive_restarts_and_reject_impostors() -> Result<()> {
    let room = Room::new().await?;
    let addr = room.service.local_addr()?;
    let invite = room.service.invite()?;
    let fake = Nearby::open(room.dir.path().join("impostor"))?
        .listen(NAME, LOCAL, 0)
        .await?;
    assert!(matches!(
        room.guest.pair_at(&invite, fake.local_addr()?).await,
        Err(Error::Connection(_))
    ));
    assert_eq!(room.guest.paired_host(NAME)?, None);
    room.guest.pair_at(&invite, addr).await?.close();
    room.service.accept().await?;
    drop(room.service);
    let guest = Nearby::open(room.dir.path().join("phone"))?;
    let host = Nearby::open(room.dir.path().join("teacher"))?;
    assert!(matches!(
        guest.pair_at(&fake.invite()?, fake.local_addr()?).await,
        Err(Error::PinConflict)
    ));
    assert!(matches!(
        guest.connect_at(NAME, fake.local_addr()?).await,
        Err(Error::Connection(_))
    ));
    let restarted = host.listen(NAME, LOCAL, 0).await?;
    let session = guest.connect_at(NAME, restarted.local_addr()?).await?;
    assert_eq!(session.peer(), room.host.id());
    assert_eq!(restarted.accept().await?.peer(), room.guest.id());
    let wrong = host.listen("office", LOCAL, 0).await?;
    assert!(matches!(
        guest.connect_at(NAME, wrong.local_addr()?).await,
        Err(Error::Denied)
    ));
    guest.forget(NAME)?;
    assert!(matches!(guest.connect(NAME).await, Err(Error::Unpaired)));
    Ok(())
}

#[tokio::test]
async fn follow_reconnects_without_replaying_commands() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let room = Room::new().await?;
        let addr = room.service.local_addr()?;
        room.guest
            .pair_at(&room.service.invite()?, addr)
            .await?
            .close();
        room.service.accept().await?;
        let mut sessions = std::pin::pin!(room.guest.follow_at(NAME, addr));
        let first = sessions.next().await.unwrap()?;
        let remote = room.service.accept().await?;
        first.send("before").await?;
        assert_eq!(remote.recv().await?, b"before"[..]);
        remote.close();
        let second = sessions.next().await.unwrap()?;
        let next = room.service.accept().await?;
        second.send("after").await?;
        assert_eq!(next.recv().await?, b"after"[..]);
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn rejects_invalid_inputs_before_dialing() -> Result<()> {
    for bad in ["", "opx1.a.b.c", "opx1.a.b.c.d", "opx1..."] {
        assert!(bad.parse::<Invitation>().is_err());
    }
    let room = Room::new().await?;
    for bad in ["", "A", "../name", "a.b", &"a".repeat(49)] {
        assert!(matches!(
            room.host.paired_host(bad),
            Err(Error::InvalidName)
        ));
    }
    let invite = room.service.invite()?;
    assert!(matches!(
        room.guest.pair_at(&invite, "192.0.2.1:1234".parse()?).await,
        Err(Error::InvalidAddress)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires an active LAN with multicast and local network permission"]
async fn discover_and_reconnect_by_name() -> Result<()> {
    let room = Room::new().await?;
    let advertised = room.host.advertise(NAME).await?;
    let invite = advertised.invite()?;
    room.guest.pair(&invite).await?.close();
    advertised.accept().await?;
    // Each reconnect starts a new multicast browser. A later query must
    // still resolve a usable endpoint after the initial announcements.
    for _ in 0..3 {
        let session = room.guest.connect(NAME).await?;
        session.send("hello").await?;
        assert_eq!(advertised.accept().await?.recv().await?, b"hello"[..]);
        session.close();
    }
    Ok(())
}
