//! Shared in-process adapter. Handles are opaque, process-local and never reused.
#![forbid(unsafe_code)]

use std::{
    collections::HashMap,
    net::SocketAddrV4,
    str::from_utf8,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, stream::BoxStream};
use openprox::{DirectLink, Invitation, Nearby, PathOffer, Service, Session, Transport};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

type Sessions = BoxStream<'static, openprox::Result<Session>>;

enum Object {
    Device(Nearby),
    Link(Box<DirectLink>),
    Listener(Box<Service>),
    Connection(Box<Session>),
    Offer(Mutex<Option<PathOffer>>),
    Follow(AsyncMutex<Sessions>),
    Reader(AsyncMutex<quinn::RecvStream>),
    Writer(AsyncMutex<quinn::SendStream>),
}

struct Entry {
    object: Object,
    stop: CancellationToken,
}

static OBJECTS: LazyLock<Mutex<HashMap<u32, Arc<Entry>>>> = LazyLock::new(Default::default);
static NEXT: AtomicU32 = AtomicU32::new(1);

#[derive(Default)]
pub struct Reply {
    pub handle: u32,
    pub data: Vec<u8>,
}

fn register(object: Object) -> Result<Reply> {
    let handle = NEXT
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| anyhow::anyhow!("handle space exhausted"))?;
    OBJECTS.lock().unwrap().insert(
        handle,
        Arc::new(Entry {
            object,
            stop: CancellationToken::new(),
        }),
    );
    Ok(Reply {
        handle,
        data: Vec::new(),
    })
}

fn bytes(data: impl Into<Vec<u8>>) -> Result<Reply> {
    Ok(Reply {
        handle: 0,
        data: data.into(),
    })
}

/// Removing a handle also wakes pending operations, including a blocked accept.
pub fn close(handle: u32) {
    let entry = OBJECTS.lock().unwrap().remove(&handle);
    if let Some(entry) = entry {
        entry.stop.cancel();
        if let Object::Connection(session) = &entry.object {
            session.close();
        }
    }
}

fn find(handle: u32) -> Result<Arc<Entry>> {
    let objects = OBJECTS.lock().unwrap();
    objects.get(&handle).cloned().context("closed handle")
}

pub async fn call(handle: u32, op: &str, data: &[u8], option: &str) -> Result<Reply> {
    if handle == 0 && op == "open" {
        ensure!(!data.is_empty(), "empty identity directory");
        return register(Object::Device(Nearby::open(from_utf8(data)?)?));
    }
    // Never hold the registry lock across I/O.
    let entry = find(handle)?;
    tokio::select! {
        biased;
        _ = entry.stop.cancelled() => bail!("closed handle"),
        reply = dispatch(&entry.object, op, data, option) => reply,
    }
}

fn medium(name: &[u8]) -> Result<openprox::Path> {
    use openprox::Path::*;
    Ok(match name {
        b"" | b"peer-wifi" => PeerWifi,
        b"ble" => Bluetooth,
        b"l2cap" => L2cap,
        b"classic" => Classic,
        b"wifi-direct" => WifiDirect,
        b"hotspot" => Hotspot,
        b"webrtc" => WebRtc,
        b"nearby" => Nearby,
        _ => bail!("unknown platform link"),
    })
}

async fn dispatch(object: &Object, op: &str, data: &[u8], option: &str) -> Result<Reply> {
    use Object::*;
    let text = || from_utf8(data);
    let selected;
    let (object, option) = match (object, option, op) {
        (Device(d), "ble" | "auto", "advertise" | "pair" | "connect" | "follow") => {
            selected = Device(d.with_transport(if option == "ble" {
                Transport::Bluetooth
            } else {
                Transport::Auto
            }));
            (&selected, "")
        }
        _ => (object, option),
    };
    match (object, op) {
        (Device(d), "link") => {
            let device = if option == "auto" {
                d.with_transport(Transport::Auto)
            } else {
                d.clone()
            };
            let link = device.open_path(medium(data)?)?;
            return register(Link(Box::new(link)));
        }
        (Device(d), "hint") => {
            let input = text()?;
            let hint = if input.contains('.') {
                let inv: Invitation = input.parse()?;
                openprox::discovery_id(inv.service(), &inv.host())
            } else {
                openprox::discovery_id(
                    input,
                    &d.paired_host(input)?
                        .context("pair with this service first")?,
                )
            };
            return bytes(hint);
        }
        (Listener(s), "hint") => return bytes(s.discovery_id()),
        (Listener(s), "link") => {
            let link = s.open_path(medium(data)?)?;
            return register(Link(Box::new(link)));
        }
        (Listener(s), "bluetooth") => return bytes([s.has_bluetooth() as u8]),
        (Link(l), "pull") => return bytes(l.pull().await?),
        (Link(l), "poll") => return bytes(l.try_pull()?.unwrap_or_default()),
        (Link(l), "push") => l.push(data)?,
        (Link(l), "fragment") => {
            return bytes(l.fragment(*data.first().context("frame size required")?)?);
        }
        (Link(l), "ingest") => l.ingest(data)?,
        (Link(l), "pair") => {
            return register(Connection(Box::new(l.pair(&text()?.parse()?).await?)));
        }
        (Link(l), "connect") => return register(Connection(Box::new(l.connect(text()?).await?))),
        (Device(d), "advertise") if option == "direct" => {
            return register(Listener(Box::new(d.direct(text()?)?)));
        }
        (Device(d), "id") => return bytes(d.id()),
        (Device(d), "advertise") => {
            let name = text()?;
            let listener = if option.is_empty() {
                d.advertise(name).await?
            } else {
                let addr: SocketAddrV4 = option.parse()?;
                d.listen(name, *addr.ip(), addr.port()).await?
            };
            return register(Listener(Box::new(listener)));
        }
        (Device(d), "pair") => {
            let invitation: Invitation = text()?.parse()?;
            let session = if option.is_empty() {
                d.pair(&invitation).await?
            } else {
                d.pair_at(&invitation, option.parse()?).await?
            };
            return register(Connection(Box::new(session)));
        }
        (Device(d), "connect") => {
            let session = if option.is_empty() {
                d.connect(text()?).await?
            } else {
                d.connect_at(text()?, option.parse()?).await?
            };
            return register(Connection(Box::new(session)));
        }
        (Device(d), "follow") => {
            let stream = if option.is_empty() {
                d.follow(text()?).boxed()
            } else {
                d.follow_at(text()?, option.parse()?).boxed()
            };
            return register(Follow(AsyncMutex::new(stream)));
        }
        (Device(d), "forget") => d.forget(text()?)?,
        (Device(d), "revoke") => d.revoke(
            option,
            data.try_into().context("expected 32-byte guest ID")?,
        )?,
        (Listener(s), "address") => return bytes(s.local_addr()?.to_string()),
        (Listener(s), "invite") => return bytes(s.invite()?.encode()),
        (Listener(s), "accept") => return register(Connection(Box::new(s.accept().await?))),
        (Follow(s), "next") => {
            let session = s.lock().await.next().await.context("follow ended")??;
            return register(Connection(Box::new(session)));
        }
        // Path setup over a live session. The reply to "next_offer" names its medium.
        (Connection(s), "request_path") => return bytes(s.request_path(option, data).await?),
        (Connection(s), "next_offer") => {
            let offer = s.next_offer().await?;
            let kind = offer.kind().as_bytes().to_vec();
            let mut reply = register(Offer(Mutex::new(Some(offer))))?;
            reply.data = kind;
            return Ok(reply);
        }
        (Offer(o), "body") => {
            let offer = o.lock().unwrap();
            return bytes(offer.as_ref().context("offer already answered")?.body());
        }
        (Offer(o), "answer") => {
            let offer = o.lock().unwrap().take();
            offer
                .context("offer already answered")?
                .answer(data)
                .await?;
        }
        // These hold their path open until it ends or either handle is closed.
        #[cfg(feature = "webrtc")]
        (Device(_) | Listener(_), "webrtc") => {
            let entry = find(option.parse()?)?;
            let ice: Vec<String> = text()?.split_whitespace().map(str::to_owned).collect();
            let work = async {
                match (object, &entry.object) {
                    (Device(d), Connection(s)) => d.hold_webrtc(s, &ice).await?,
                    (Listener(l), Connection(s)) => l.serve_webrtc(s, &ice).await?,
                    (Listener(l), Offer(o)) => {
                        let offer = o.lock().unwrap().take();
                        l.answer_webrtc(offer.context("offer already answered")?, &ice)
                            .await?
                    }
                    _ => bail!("expected session"),
                }
                anyhow::Ok(())
            };
            tokio::select! {
                _ = entry.stop.cancelled() => bail!("closed handle"),
                result = work => result?,
            }
        }
        #[cfg(not(feature = "webrtc"))]
        (Device(_) | Listener(_), "webrtc") => bail!("built without the webrtc feature"),
        (Connection(s), "live") => return bytes([u8::from(!s.is_closed())]),
        (Connection(s), "path") => return bytes(s.path().as_str().as_bytes()),
        (Connection(s), "upgrade") => {
            let candidate = find(option.parse()?)?;
            let Link(link) = &candidate.object else {
                bail!("expected link")
            };
            tokio::select! {
                _=candidate.stop.cancelled()=>bail!("closed link"),
                result=s.hold_upgrade(link)=>result?,
            }
        }
        (Connection(s), "peer") => return bytes(s.peer()),
        (Connection(s), "send") => s.send(data).await?,
        (Connection(s), "recv") => return bytes(s.recv().await?),
        (Connection(s), "send_datagram") => {
            ensure!(
                data.len() <= openprox::MAX_DATAGRAM,
                "datagram exceeds 1100 bytes"
            );
            s.send_datagram(data.to_vec())?;
        }
        (Connection(s), "recv_datagram") => return bytes(s.recv_datagram().await?),
        (Connection(s), "open_stream") => {
            return register(Writer(AsyncMutex::new(s.open_stream().await?)));
        }
        (Connection(s), "accept_stream") => {
            return register(Reader(AsyncMutex::new(s.accept_stream().await?)));
        }
        (Reader(s), "read") => {
            let mut buf = vec![0; 64 * 1024];
            let n = s.lock().await.read(&mut buf).await?.unwrap_or_default();
            buf.truncate(n);
            return bytes(buf);
        }
        (Writer(s), "write") => s.lock().await.write_all(data).await?,
        (Writer(s), "finish") => s.lock().await.finish()?,
        _ => bail!("invalid operation for handle"),
    }
    Ok(Reply::default())
}
