use anyhow::Result;
use openprox::{DirectLink, MAX_DATAGRAM, Nearby, Path};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

struct Wire {
    client: Arc<DirectLink>,
    online: Arc<AtomicBool>,
    _tasks: JoinSet<()>,
}
impl Wire {
    fn new(client: DirectLink, host: DirectLink, delay: u64) -> Self {
        let (client, host) = (Arc::new(client), Arc::new(host));
        let online = Arc::new(AtomicBool::new(true));
        let mut tasks = JoinSet::new();
        for (a, b) in [(&client, &host), (&host, &client)] {
            let (a, b, on) = (a.clone(), b.clone(), online.clone());
            tasks.spawn(async move {
                while let Ok(packet) = a.pull().await {
                    if delay > 0 {
                        sleep(Duration::from_millis(delay)).await
                    }
                    if on.load(Ordering::Acquire) && b.push(&packet).is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            client,
            online,
            _tasks: tasks,
        }
    }
}

#[tokio::test]
async fn live_upgrade_preserves_stream_and_falls_back_on_silent_loss() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir()?;
        let a = Nearby::open(dir.path().join("a"))?;
        let b = Nearby::open(dir.path().join("b"))?;
        let service = b.direct("room")?;
        let original = Wire::new(a.open_bluetooth_link()?, service.open_bluetooth_link()?, 6);
        let client = original.client.pair(&service.invite()?).await?;
        let host = service.accept().await?;
        assert_eq!(client.path(), Path::Bluetooth);
        let mut send = client.open_stream().await?;
        send.write_all(b"begin").await?;
        let mut read = host.accept_stream().await?;
        let mut begin = [0; 5];
        read.read_exact(&mut begin).await?;
        assert_eq!(&begin, b"begin");

        let fast = Wire::new(a.open_link()?, service.open_link()?, 0);
        assert!(client.try_upgrade(&fast.client).await?);
        assert_eq!(client.path(), Path::PeerWifi);
        assert_eq!(host.path(), Path::PeerWifi);
        // Pause the original wire to prove both directions actually switched.
        original.online.store(false, Ordering::Release);
        send.write_all(&vec![42; 1024 * 1024]).await?;
        let mut body = vec![0; 1024 * 1024];
        read.read_exact(&mut body).await?;
        assert_eq!(body, vec![42; 1024 * 1024]);
        host.send_datagram(vec![9; MAX_DATAGRAM])?;
        assert_eq!(client.recv_datagram().await?, vec![9; MAX_DATAGRAM]);
        assert!(
            timeout(Duration::from_millis(40), service.accept())
                .await
                .is_err()
        );

        original.online.store(true, Ordering::Release);
        fast.online.store(false, Ordering::Release);
        client.send("during failure").await?;
        while client.path() != Path::Bluetooth || host.path() != Path::Bluetooth {
            sleep(Duration::from_millis(30)).await
        }
        assert_eq!(host.recv().await?, b"during failure"[..]);
        send.write_all(b"end").await?;
        send.finish()?;
        assert_eq!(read.read_to_end(3).await?, b"end");
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn reject_wrong_host_slow_path_and_revoked_client() -> Result<()> {
    timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir()?;
        let a = Nearby::open(dir.path().join("a"))?;
        let b = Nearby::open(dir.path().join("b"))?;
        let service = b.direct("room")?;
        let original = Wire::new(a.open_bluetooth_link()?, service.open_bluetooth_link()?, 1);
        let client = original.client.pair(&service.invite()?).await?;
        let host = service.accept().await?;
        let other = Nearby::open(dir.path().join("other"))?.direct("room")?;
        let wrong = Wire::new(a.open_link()?, other.open_link()?, 0);
        assert!(client.try_upgrade(&wrong.client).await.is_err());
        let slow = Wire::new(a.open_link()?, service.open_link()?, 40);
        assert!(!client.try_upgrade(&slow.client).await?);
        b.revoke("room", &a.id())?;
        let revoked = Wire::new(a.open_link()?, service.open_link()?, 0);
        assert!(client.try_upgrade(&revoked.client).await.is_err());
        assert_eq!(client.path(), Path::Bluetooth);
        client.send("still here").await?;
        assert_eq!(host.recv().await?, b"still here"[..]);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
#[ignore = "requires an active LAN with multicast and local network permission"]
async fn auto_finds_a_lan_after_bluetooth_pairing() -> Result<()> {
    timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir()?;
        let a = Nearby::open(dir.path().join("a"))?.with_transport(openprox::Transport::Auto);
        let b = Nearby::open(dir.path().join("b"))?;
        let service = b.advertise("switch").await?;
        let wire = Wire::new(a.open_bluetooth_link()?, service.open_bluetooth_link()?, 12);
        let client = wire.client.pair(&service.invite()?).await?;
        let host = service.accept().await?;
        while client.path() != Path::Lan {
            sleep(Duration::from_millis(30)).await
        }
        assert_eq!(host.path(), Path::Lan);
        wire.online.store(false, Ordering::Release);
        client.send("upgraded").await?;
        assert_eq!(host.recv().await?, b"upgraded"[..]);
        assert!(
            timeout(Duration::from_millis(60), service.accept())
                .await
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn path_offers_are_separate_from_application_streams() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir()?;
        let a = Nearby::open(dir.path().join("a"))?;
        let b = Nearby::open(dir.path().join("b"))?;
        let service = b.direct("room")?;
        for path in [
            Path::Classic,
            Path::L2cap,
            Path::WifiDirect,
            Path::Hotspot,
            Path::WebRtc,
        ] {
            let link = Wire::new(a.open_path(path)?, service.open_path(path)?, 0);
            let client = link.client.pair(&service.invite()?).await?;
            let host = service.accept().await?;
            assert_eq!((client.path(), host.path()), (path, path));
            assert!(client.request_path("x", &[0; 65537]).await.is_err());
            host.send(b"application").await?;
            let (reply, offer) = tokio::join!(client.request_path("hotspot", b"hello"), async {
                let offer = host.next_offer().await?;
                assert_eq!((offer.kind(), offer.body()), ("hotspot", &b"hello"[..]));
                offer.answer(b"answer").await
            });
            offer?;
            assert_eq!(reply?, b"answer");
            // An unanswered offer is a refusal, and leaves the session usable.
            let (reply, offer) = tokio::join!(client.request_path("hotspot", b""), async {
                host.next_offer().await.map(drop)
            });
            offer?;
            assert!(matches!(reply, Err(openprox::Error::Denied)));
            assert_eq!(client.recv().await?, &b"application"[..]);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[cfg(feature = "webrtc")]
#[tokio::test]
async fn webrtc_carries_a_live_session_and_falls_back() -> Result<()> {
    timeout(Duration::from_secs(60), async {
        let dir = tempfile::tempdir()?;
        let a = Nearby::open(dir.path().join("a"))?;
        let b = Nearby::open(dir.path().join("b"))?;
        let service = b.direct("room")?;
        let original = Wire::new(a.open_bluetooth_link()?, service.open_bluetooth_link()?, 40);
        let client = Arc::new(original.client.pair(&service.invite()?).await?);
        let host = Arc::new(service.accept().await?);
        let mut send = client.open_stream().await?;
        send.write_all(b"begin").await?;
        let mut read = host.accept_stream().await?;
        read.read_exact(&mut [0; 5]).await?;

        let mut tasks = JoinSet::new();
        let peer = host.clone();
        let service = Arc::new(service);
        let listener = service.clone();
        tasks.spawn(async move { listener.serve_webrtc(&peer, &[]).await });
        let (device, session) = (a.clone(), client.clone());
        let upgrade = tokio::spawn(async move { device.hold_webrtc(&session, &[]).await });
        while client.path() != Path::WebRtc || host.path() != Path::WebRtc {
            assert!(!upgrade.is_finished(), "{:?}", upgrade.await);
            sleep(Duration::from_millis(20)).await;
        }
        original.online.store(false, Ordering::Release);
        let body = vec![42; 1024 * 1024];
        let mut received = vec![0; body.len()];
        tokio::try_join!(
            async { Ok::<_, anyhow::Error>(send.write_all(&body).await?) },
            async { Ok(read.read_exact(&mut received).await?) }
        )?;
        assert_eq!(body, received);

        // Cancelling the holder tears down the data channel.
        original.online.store(true, Ordering::Release);
        upgrade.abort();
        while client.path() != Path::Bluetooth || host.path() != Path::Bluetooth {
            sleep(Duration::from_millis(20)).await;
        }
        client.send(b"still here").await?;
        assert_eq!(host.recv().await?, &b"still here"[..]);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
