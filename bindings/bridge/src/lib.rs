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
use openprox::{Invitation, Nearby, Service, Session};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

type Sessions = BoxStream<'static, openprox::Result<Session>>;

enum Object {
    Device(Nearby),
    Listener(Service),
    Connection(Box<Session>),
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

pub async fn call(handle: u32, op: &str, data: &[u8], option: &str) -> Result<Reply> {
    if handle == 0 && op == "open" {
        ensure!(!data.is_empty(), "empty identity directory");
        return register(Object::Device(Nearby::open(from_utf8(data)?)?));
    }
    // Never hold the registry lock across I/O.
    let entry = OBJECTS
        .lock()
        .unwrap()
        .get(&handle)
        .cloned()
        .context("closed handle")?;
    tokio::select! {
        biased;
        _ = entry.stop.cancelled() => bail!("closed handle"),
        reply = dispatch(&entry.object, op, data, option) => reply,
    }
}

async fn dispatch(object: &Object, op: &str, data: &[u8], option: &str) -> Result<Reply> {
    use Object::*;
    let text = || from_utf8(data);
    match (object, op) {
        (Device(d), "id") => return bytes(d.id()),
        (Device(d), "advertise") => {
            let name = text()?;
            let listener = if option.is_empty() {
                d.advertise(name).await?
            } else {
                let addr: SocketAddrV4 = option.parse()?;
                d.listen(name, *addr.ip(), addr.port()).await?
            };
            return register(Listener(listener));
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
