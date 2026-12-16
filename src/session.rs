use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use std::time::Duration;
use tokio::{sync::Mutex, time::timeout};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::{Error, PeerId, Result};

/// Maximum application bytes per ordered message.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// Conservative payload ceiling, also subject to the negotiated path limit.
pub const MAX_DATAGRAM: usize = 1100;

fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(MAX_MESSAGE)
        .new_codec()
}

const MAX_OFFER: usize = 64 * 1024;
// Starting a Wi-Fi group can take several seconds on a phone.
const OFFER_TIMEOUT: Duration = Duration::from_secs(25);

/// An authenticated request to prepare another path for this session.
pub struct PathOffer {
    kind: String,
    body: Vec<u8>,
    tx: SendStream,
}
impl PathOffer {
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn body(&self) -> &[u8] {
        &self.body
    }
    /// Accept, returning the parameters the client needs to reach this path.
    pub async fn answer(mut self, body: &[u8]) -> Result<()> {
        if body.len() > MAX_OFFER {
            return Err(Error::TooLarge);
        }
        self.tx.write_all(&[0]).await?;
        self.tx.write_all(body).await?;
        self.tx.finish().map_err(|_| Error::Closed)
    }
}

/// An authorized connection. Send and receive may run concurrently.
pub struct Session {
    pub(crate) route: Option<std::sync::Arc<crate::upgrade::Route>>,
    pub(crate) discovery: Option<tokio_util::sync::DropGuard>,
    pub(crate) radio: Option<tokio_util::sync::DropGuard>,
    _endpoint: Endpoint,
    pub(crate) connection: Connection,
    remote: PeerId,
    tx: Mutex<FramedWrite<SendStream, LengthDelimitedCodec>>,
    rx: Mutex<FramedRead<RecvStream, LengthDelimitedCodec>>,
}

impl Session {
    pub(crate) fn new(
        endpoint: Endpoint,
        connection: Connection,
        remote: PeerId,
        tx: SendStream,
        rx: RecvStream,
    ) -> Self {
        let _ = tx.set_priority(10);
        Self {
            _endpoint: endpoint,
            discovery: None,
            radio: None,
            route: None,
            connection,
            remote,
            tx: Mutex::new(FramedWrite::new(tx, codec())),
            rx: Mutex::new(FramedRead::new(rx, codec())),
        }
    }

    pub fn peer(&self) -> PeerId {
        self.remote
    }

    /// Ask the peer to prepare a path on `kind` and return its answer. The exchange
    /// uses its own bidirectional stream, so it never mixes with application data.
    pub async fn request_path(&self, kind: &str, body: &[u8]) -> Result<Vec<u8>> {
        if kind.is_empty() || kind.len() > 32 || body.len() > MAX_OFFER {
            return Err(Error::TooLarge);
        }
        let exchange = async {
            let (mut tx, mut rx) = self.connection.open_bi().await?;
            tx.write_all(&[kind.len() as u8]).await?;
            tx.write_all(kind.as_bytes()).await?;
            tx.write_all(body).await?;
            tx.finish().map_err(|_| Error::Closed)?;
            let mut reply = rx
                .read_to_end(MAX_OFFER + 1)
                .await
                .map_err(|_| Error::InvalidOffer)?;
            match reply.first() {
                Some(0) => Ok(reply.split_off(1)),
                _ => Err(Error::Denied),
            }
        };
        timeout(OFFER_TIMEOUT, exchange)
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// Wait for the peer's next path request. Dropping the offer declines it.
    pub async fn next_offer(&self) -> Result<PathOffer> {
        loop {
            let (tx, mut rx) = self.connection.accept_bi().await?;
            let read = timeout(Duration::from_secs(5), rx.read_to_end(MAX_OFFER + 33)).await;
            let Ok(Ok(bytes)) = read else { continue };
            let Some((&len, rest)) = bytes.split_first() else {
                continue;
            };
            let len = len as usize;
            if !(1..=32).contains(&len) || rest.len() < len {
                continue;
            }
            let (kind, body) = rest.split_at(len);
            let Ok(kind) = std::str::from_utf8(kind) else {
                continue;
            };
            return Ok(PathOffer {
                kind: kind.into(),
                body: body.into(),
                tx,
            });
        }
    }

    /// Queue one reliable, ordered message. Await an application reply for delivery confirmation.
    pub async fn send(&self, data: impl AsRef<[u8]>) -> Result<()> {
        let data = data.as_ref();
        if data.len() > MAX_MESSAGE {
            return Err(Error::TooLarge);
        }
        self.tx
            .lock()
            .await
            .send(Bytes::copy_from_slice(data))
            .await?;
        Ok(())
    }

    /// Read one ordered message. Safe to use in tokio::select!.
    pub async fn recv(&self) -> Result<Bytes> {
        match self.rx.lock().await.next().await {
            Some(Ok(data)) => Ok(data.freeze()),
            Some(Err(e)) => Err(e.into()),
            None => Err(Error::Closed),
        }
    }

    /// Open an independent reliable byte stream. Write data before waiting for a reply.
    pub async fn open_stream(&self) -> Result<SendStream> {
        Ok(self.connection.open_uni().await?)
    }

    pub async fn accept_stream(&self) -> Result<RecvStream> {
        Ok(self.connection.accept_uni().await?)
    }

    /// Send a time-sensitive update. Congestion can discard older queued packets.
    pub fn send_datagram(&self, data: impl Into<Bytes>) -> Result<()> {
        let data = data.into();
        if data.len() > MAX_DATAGRAM {
            return Err(Error::TooLarge);
        }
        Ok(self.connection.send_datagram(data)?)
    }

    pub async fn recv_datagram(&self) -> Result<Bytes> {
        let data = self.connection.read_datagram().await?;
        if data.len() > MAX_DATAGRAM {
            return Err(Error::TooLarge);
        }
        Ok(data)
    }

    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    pub async fn closed(&self) {
        self.connection.closed().await;
    }
    pub fn close(&self) {
        self.connection.close(0u32.into(), b"done");
        if let Some(route) = &self.route {
            route.close();
        }
        if let Some(guard) = &self.radio {
            guard.token().cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::BytesMut;
    use tokio_util::codec::{Decoder, Encoder};

    #[test]
    fn wire_example_and_oversize_prefix() {
        let mut codec = codec();
        let mut buf = BytesMut::new();
        codec
            .encode(Bytes::from_static(b"next slide"), &mut buf)
            .unwrap();
        assert_eq!(&buf[..], b"\0\0\0\x0anext slide");
        let mut partial = buf.split_to(5);
        assert!(codec.decode(&mut partial).unwrap().is_none());
        partial.extend_from_slice(&buf);
        assert_eq!(
            codec.decode(&mut partial).unwrap().unwrap(),
            b"next slide"[..]
        );
        partial.extend_from_slice(&[0x00, 0x10, 0x00, 0x01]);
        assert!(codec.decode(&mut partial).is_err());
    }
}
