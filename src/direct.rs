//! A point-to-point packet interface for radios that don't expose an IP socket.
//! Each link belongs to exactly one remote peer. No traffic reaches the OS IP stack.
use crate::{Error, Invitation, Nearby, Result, Session, service::Acceptor, tls};
use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, Endpoint, EndpointConfig, TokioRuntime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    io::{self, IoSliceMut},
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::{CancellationToken, PollSender};

/// Packet size negotiated with QUIC. Adapters with smaller frames must reassemble first.
pub const MAX_PACKET: usize = 1200;
pub(crate) const RADIO_TIMEOUT: Duration = Duration::from_secs(60);
const QUEUE: usize = 32;

// Quinn requires a socket address even on non-IP transports. These identifiers are
// internal to a single endpoint. No socket is bound, and no packet is routed to them.
pub(crate) fn address(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

#[derive(Debug)]
struct Socket {
    incoming: Mutex<mpsc::Receiver<Bytes>>,
    outgoing: mpsc::Sender<Bytes>,
    host: bool,
}

#[derive(Debug)]
struct Writable(PollSender<Bytes>);
impl UdpPoller for Writable {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.0.poll_reserve(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(())) => {
                self.0.abort_send();
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable(PollSender::new(self.outgoing.clone())))
    }

    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        if t.contents.len() > MAX_PACKET {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.outgoing
            .try_send(Bytes::copy_from_slice(t.contents))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
                mpsc::error::TrySendError::Closed(_) => io::ErrorKind::BrokenPipe.into(),
            })
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut incoming = self.incoming.lock().unwrap();
        let packet = match incoming.poll_recv(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(None) => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Poll::Ready(Some(p)) => p,
        };
        let len = packet.len();
        if bufs[0].len() < len {
            return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
        }
        bufs[0][..len].copy_from_slice(&packet);
        meta[0] = RecvMeta {
            addr: address(if self.host { 2 } else { 1 }),
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
        };
        Poll::Ready(Ok(1))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(address(if self.host { 1 } else { 2 }))
    }
}

/// A single radio path. Forward pull() packets to the peer and push() received
/// packets here. Keep the link alive for the lifetime of its sessions.
pub struct DirectLink {
    frames: Mutex<Frames>,
    device: Nearby,
    endpoint: Endpoint,
    switch: Arc<crate::Switch>,
    incoming: mpsc::Sender<Bytes>,
    outgoing: AsyncMutex<mpsc::Receiver<Bytes>>,
    stop: CancellationToken,
    pub(crate) host: bool,
}

impl Nearby {
    /// Prepare a platform-managed BLE link, with optional LAN upgrade discovery.
    pub fn open_bluetooth_link(&self) -> Result<DirectLink> {
        DirectLink::with_kind(self.clone(), None, crate::Path::Bluetooth)
    }

    /// Attach an application-provided packet link.
    pub fn open_nearby_link(&self) -> Result<DirectLink> {
        self.open_path(crate::Path::Nearby)
    }

    /// Attach a platform path. LAN uses a separate UDP socket.
    pub fn open_path(&self, kind: crate::Path) -> Result<DirectLink> {
        if kind == crate::Path::Lan {
            return Err(crate::Error::InvalidAddress);
        }
        DirectLink::with_kind(self.clone(), None, kind)
    }

    /// Prepare a client for a platform-managed link, without creating any IP sockets.
    pub fn open_link(&self) -> Result<DirectLink> {
        DirectLink::open(self.clone(), None)
    }
}

impl DirectLink {
    pub(crate) fn kind(&self) -> crate::Path {
        self.switch.kind
    }

    pub(crate) fn open(device: Nearby, server: Option<Acceptor>) -> Result<Self> {
        Self::with_kind(device, server, crate::Path::PeerWifi)
    }

    pub(crate) fn with_kind(
        device: Nearby,
        server: Option<Acceptor>,
        kind: crate::Path,
    ) -> Result<Self> {
        let host = server.is_some();
        let (incoming, rx) = mpsc::channel(QUEUE);
        let (tx, outgoing) = mpsc::channel(QUEUE);
        let socket = Socket {
            incoming: Mutex::new(rx),
            outgoing: tx,
            host,
        };
        let mut config = EndpointConfig::default();
        config
            .max_udp_payload_size(MAX_PACKET as u16)
            .expect("QUIC minimum MTU");
        let tls = if host {
            Some(tls::direct_server(&device)?)
        } else {
            None
        };
        let switch = crate::Switch::new(Arc::new(socket), kind);
        let endpoint = Endpoint::new_with_abstract_socket(
            config,
            tls,
            switch.clone(),
            Arc::new(TokioRuntime),
        )?;
        let stop = server
            .as_ref()
            .map(|a| a.stop.child_token())
            .unwrap_or_default();
        if let Some(acceptor) = server {
            let ep = endpoint.clone();
            let routes = switch.clone();
            let service_closed = acceptor.stop.clone();
            let closed = stop.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _=closed.cancelled()=>{},
                    _=acceptor.serve(ep.clone(),RADIO_TIMEOUT,Some(routes.clone()))=>{},
                }
                if service_closed.is_cancelled() || !routes.upgraded() {
                    ep.close(0u32.into(), b"link closed");
                }
            });
        }
        Ok(Self {
            switch,
            frames: Mutex::default(),
            device,
            endpoint,
            incoming,
            outgoing: AsyncMutex::new(outgoing),
            stop,
            host,
        })
    }

    /// Returns the next encrypted transport packet. A closed link wakes pending reads.
    pub async fn pull(&self) -> Result<Bytes> {
        tokio::select! {
            biased;
            _=self.stop.cancelled()=>Err(Error::Closed),
            p=async {self.outgoing.lock().await.recv().await}=>p.ok_or(Error::Closed),
        }
    }

    pub fn try_pull(&self) -> Result<Option<Bytes>> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let Ok(mut rx) = self.outgoing.try_lock() else {
            return Ok(None);
        };
        match rx.try_recv() {
            Ok(p) => Ok(Some(p)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(mpsc::error::TryRecvError::Disconnected) => Err(Error::Closed),
        }
    }

    /// Supply exactly one complete packet. A congested receive queue drops packets
    /// like UDP. QUIC handles retransmission for reliable application data.
    pub fn push(&self, packet: &[u8]) -> Result<()> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if packet.is_empty() || packet.len() > MAX_PACKET {
            return Err(Error::InvalidPacket);
        }
        match self.incoming.try_send(Bytes::copy_from_slice(packet)) {
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Error::Closed),
            _ => Ok(()),
        }
    }

    pub async fn pair(&self, invitation: &Invitation) -> Result<Session> {
        self.dial(invitation.service(), Some(invitation)).await
    }

    pub async fn connect(&self, name: &str) -> Result<Session> {
        self.dial(name, None).await
    }

    async fn dial(&self, name: &str, invite: Option<&Invitation>) -> Result<Session> {
        if self.host {
            return Err(Error::WrongRole);
        }
        let host = self.device.expected_host(name, invite)?;
        let dial = async {
            let connected = self.handshake(host).await?;
            self.device
                .admission(connected, name, invite, host, RADIO_TIMEOUT)
                .await
        };
        tokio::select! {
            biased;
            _=self.stop.cancelled()=>Err(Error::Closed),
            r=tokio::time::timeout(RADIO_TIMEOUT,dial)=>{
                let mut session=r.map_err(|_|Error::Timeout)??;
                if self.device.transport==crate::Transport::Auto{session.watch_lan(self.device.clone())}
                Ok(session)
            },
        }
    }
    pub(crate) async fn handshake(&self, host: crate::PeerId) -> Result<crate::Connected> {
        let config = tls::direct_client(&self.device, host)?;
        let conn = self
            .endpoint
            .connect_with(config, address(1), "openprox.local")?
            .await?;
        Ok((self.endpoint.clone(), conn, Some(self.switch.clone())))
    }
    pub fn close(&self) {
        self.stop.cancel();
        if !self.switch.upgraded() {
            self.endpoint.close(0u32.into(), b"link closed");
        }
    }
}
impl Drop for DirectLink {
    fn drop(&mut self) {
        self.close();
    }
}

// GATT characteristics can carry as little as 20 bytes. With a one-byte
// header, 64 sequential fragments suffice even for a full QUIC Initial.
const START: u8 = 0x80;
const END: u8 = 0x40;

#[derive(Default)]
struct Frames {
    sending: Bytes,
    index: u8,
    receiving: Vec<u8>,
    next: u8,
}

impl DirectLink {
    /// Read a GATT value. An idle link returns a single zero byte.
    pub fn fragment(&self, limit: u8) -> Result<Vec<u8>> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        if !(20..=180).contains(&limit) {
            return Err(Error::InvalidFragment);
        }
        let mut f = self.frames.lock().unwrap();
        if f.sending.is_empty() {
            let Some(p) = self.try_pull()? else {
                return Ok(vec![0]);
            };
            f.sending = p;
            f.index = 0;
        }
        let n = f.sending.len().min(limit as usize - 1);
        let mut tag = f.index;
        if f.index == 0 {
            tag |= START
        }
        if n == f.sending.len() {
            tag |= END
        }
        let mut out = Vec::with_capacity(n + 1);
        out.push(tag);
        out.extend_from_slice(&f.sending.split_to(n));
        f.index += 1;
        Ok(out)
    }

    /// Feed one GATT value. A fresh START discards any incomplete packet.
    pub fn ingest(&self, value: &[u8]) -> Result<()> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let mut f = self.frames.lock().unwrap();
        if value == [0] {
            return Ok(());
        }
        let tag = value.first().copied().unwrap_or_default();
        let seq = tag & 63;
        let first = tag & START != 0;
        if first {
            f.next = 0;
            f.receiving.clear();
        }
        if !(2..=180).contains(&value.len())
            || first != (seq == 0)
            || seq != f.next
            || f.receiving.len() + value.len() > MAX_PACKET + 1
            || (seq == 63 && tag & END == 0)
        {
            f.receiving.clear();
            f.next = 0;
            return Err(Error::InvalidFragment);
        }
        f.receiving.extend_from_slice(&value[1..]);
        f.next += 1;
        if tag & END != 0 {
            f.next = 0;
            let r = self.push(&f.receiving);
            f.receiving.clear();
            return r;
        }
        Ok(())
    }
}
