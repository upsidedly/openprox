//! A second mutually authenticated QUIC connection can carry the encrypted
//! packets of a live session. The application connection and its stream IDs
//! never change. A failed probe cannot consume an invitation or create a session.
use crate::{Bytes, Error, Nearby, PeerId, Result, Session, tls};
use quinn::{
    AsyncUdpSocket, Connection, Endpoint, EndpointConfig, RecvStream, Runtime, SendStream,
    TokioRuntime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    collections::HashMap,
    io::{self, IoSliceMut},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_util::sync::{CancellationToken, DropGuard};

const LABEL: &[u8] = b"EXPORTER-OpenProx-path-v1";
const PROBE: usize = 1024;
const SETUP: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(15);

/// Current path carrying this session. PeerWifi includes Apple peer Wi-Fi and Android Aware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Lan,
    Bluetooth,
    PeerWifi,
    Classic,
    L2cap,
    WifiDirect,
    Hotspot,
    WebRtc,
    /// Application-supplied packet link with an unspecified medium.
    Nearby,
}
impl Path {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Bluetooth => "ble",
            Self::PeerWifi => "peer-wifi",
            Self::Classic => "classic",
            Self::L2cap => "l2cap",
            Self::WifiDirect => "wifi-direct",
            Self::Hotspot => "hotspot",
            Self::WebRtc => "webrtc",
            Self::Nearby => "nearby",
        }
    }
}

type Packet = (SocketAddr, Bytes);
type Key = [u8; 32];
#[derive(Clone, Default)]
pub(crate) struct Directory(Arc<Mutex<HashMap<Key, Weak<Route>>>>);
impl Directory {
    pub fn register(&self, route: &Arc<Route>) {
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, r| r.strong_count() > 0);
        entries.insert(route.key, Arc::downgrade(route));
    }
    fn lookup(&self, key: &Key, peer: PeerId) -> Result<Arc<Route>> {
        self.0
            .lock()
            .unwrap()
            .get(key)
            .and_then(Weak::upgrade)
            .filter(|r| r.peer == peer && !r.stop.is_cancelled())
            .ok_or(Error::Denied)
    }
}

// The host may have many clients on a single UDP socket. A route is installed
// only after admission. A candidate uses a separate endpoint and cannot recurse.
#[derive(Debug)]
pub(crate) struct Switch {
    base: Arc<dyn AsyncUdpSocket>,
    routes: Mutex<HashMap<SocketAddr, Weak<Route>>>,
    tx: mpsc::Sender<Packet>,
    rx: Mutex<mpsc::Receiver<Packet>>,
    pub kind: Path,
}
impl Switch {
    pub fn new(base: Arc<dyn AsyncUdpSocket>, kind: Path) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(128);
        Arc::new(Self {
            base,
            kind,
            tx,
            rx: Mutex::new(rx),
            routes: Mutex::default(),
        })
    }
    pub fn udp(
        addr: SocketAddr,
        mut server: Option<quinn::ServerConfig>,
    ) -> Result<(Endpoint, Arc<Self>)> {
        // Routing is scoped to the primary socket and original peer address.
        // Changes of medium are negotiated over a separately authenticated channel.
        if let Some(config) = server.as_mut() {
            config.migration(false);
        }
        let socket = TokioRuntime.wrap_udp_socket(std::net::UdpSocket::bind(addr)?)?;
        let switch = Self::new(socket, Path::Lan);
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            server,
            switch.clone(),
            Arc::new(TokioRuntime),
        )?;
        Ok((endpoint, switch))
    }
    pub fn upgraded(&self) -> bool {
        self.routes
            .lock()
            .unwrap()
            .values()
            .filter_map(Weak::upgrade)
            .any(|r| r.active.lock().unwrap().is_some())
    }
}
impl AsyncUdpSocket for Switch {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.base.clone().create_io_poller()
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        let route = self
            .routes
            .lock()
            .unwrap()
            .get(&t.destination)
            .and_then(Weak::upgrade);
        if let Some(route) = route
            && let Some(path) = route.active.lock().unwrap().as_ref()
            && t.contents.len() <= 2 * CHUNK
        {
            // A full adapter queue is packet loss. Never stall the upgraded
            // connection waiting for write readiness on an idle BLE adapter.
            match path.out.try_send(Bytes::copy_from_slice(t.contents)) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => return Ok(()),
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        self.base.try_send(t)
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if let Poll::Ready(Some((addr, packet))) = self.rx.lock().unwrap().poll_recv(cx) {
            let len = packet.len();
            if len <= bufs[0].len() {
                bufs[0][..len].copy_from_slice(&packet);
                meta[0] = RecvMeta {
                    addr,
                    len,
                    stride: len,
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
            cx.waker().wake_by_ref();
        }
        match self.base.poll_recv(cx, bufs, meta) {
            Poll::Ready(Err(_)) if self.upgraded() => Poll::Pending,
            r => r,
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.base.local_addr()
    }
    fn max_receive_segments(&self) -> usize {
        self.base.max_receive_segments()
    }
    fn may_fragment(&self) -> bool {
        self.base.may_fragment()
    }
}

struct Selected {
    kind: Path,
    out: mpsc::Sender<Bytes>,
    _cancel: DropGuard,
}

pub(crate) struct Route {
    key: Key,
    peer: PeerId,
    name: String,
    addr: SocketAddr,
    socket: Arc<Switch>,
    active: Mutex<Option<Selected>>,
    stop: CancellationToken,
    probing: tokio::sync::Mutex<()>,
    client: bool,
}
impl Drop for Route {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl Route {
    pub fn new(
        conn: &Connection,
        peer: PeerId,
        name: &str,
        socket: Arc<Switch>,
        client: bool,
    ) -> Result<Arc<Self>> {
        let mut key = [0; 32];
        conn.export_keying_material(&mut key, LABEL, name.as_bytes())
            .map_err(|_| Error::Identity)?;
        let addr = conn.remote_address();
        let route = Arc::new(Self {
            key,
            peer,
            name: name.into(),
            addr,
            socket,
            active: Mutex::default(),
            stop: CancellationToken::new(),
            probing: Default::default(),
            client,
        });
        let mut routes = route.socket.routes.lock().unwrap();
        routes.retain(|_, r| r.strong_count() > 0);
        routes.insert(addr, Arc::downgrade(&route));
        drop(routes);
        let stop = route.stop.clone();
        let original = conn.clone();
        tokio::spawn(async move {
            tokio::select! {
                _=stop.cancelled()=>{},
                _=original.closed()=>stop.cancel(),
            }
        });
        Ok(route)
    }
    pub fn kind(&self) -> Path {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.kind)
            .unwrap_or(self.socket.kind)
    }
    pub fn close(&self) {
        self.stop.cancel();
    }
    fn install(self: &Arc<Self>, channel: Channel, kind: Path) {
        let (out, rx) = mpsc::channel(64);
        let stop = self.stop.child_token();
        let next = Selected {
            kind,
            out: out.clone(),
            _cancel: stop.clone().drop_guard(),
        };
        *self.active.lock().unwrap() = Some(next);
        let route = Arc::downgrade(self);
        let inbound = self.socket.tx.clone();
        let addr = self.addr;
        let client = self.client;
        let id = out;
        tokio::spawn(async move {
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = channel.run(client, rx, inbound, addr) => {},
            }
            if let Some(route) = route.upgrade() {
                let mut active = route.active.lock().unwrap();
                if active.as_ref().is_some_and(|a| a.out.same_channel(&id)) {
                    active.take();
                }
            }
        });
    }

    async fn offer(
        self: &Arc<Self>,
        original: &Connection,
        endpoint: Endpoint,
        conn: Connection,
        kind: Path,
    ) -> Result<bool> {
        if !self.client
            || self.stop.is_cancelled()
            || original.close_reason().is_some()
            || tls::peer(&conn)? != self.peer
        {
            return Err(Error::Denied);
        }
        let Ok(_guard) = self.probing.try_lock() else {
            return Ok(false);
        };
        if self.kind() == kind {
            return Ok(false);
        }
        let (mut tx, mut rx) = conn.open_bi().await?;
        tx.write_all(&[self.name.len() as u8]).await?;
        tx.write_all(self.name.as_bytes()).await?;
        tx.write_all(&[2]).await?;
        tx.write_all(&self.key).await?;
        expect(&mut rx, 0).await?;
        let mut samples = [Duration::ZERO; 3];
        for (index, sample) in samples.iter_mut().enumerate() {
            let payload = Bytes::from(vec![index as u8; PROBE]);
            let start = Instant::now();
            conn.send_datagram(payload.clone())?;
            if conn.read_datagram().await? != payload {
                return Err(Error::Denied);
            }
            *sample = start.elapsed();
        }
        samples.sort();
        if !better(self.kind(), original.rtt(), kind, samples[1])
            || original.close_reason().is_some()
        {
            return Ok(false);
        }
        tx.write_all(&[1]).await?;
        expect(&mut rx, 1).await?;
        self.install(
            Channel {
                conn,
                tx,
                rx,
                _endpoint: endpoint,
            },
            kind,
        );
        Ok(true)
    }
}

// Require a material improvement to avoid oscillation on jitter. Give a
// routerless Wi-Fi path preference over a LAN within the measurement margin.
fn better(current: Path, rtt: Duration, next: Path, sample: Duration) -> bool {
    if current == next || next == Path::Bluetooth {
        return false;
    }
    let bluetooth = |p| matches!(p, Path::Bluetooth | Path::Classic | Path::L2cap);
    // A short Bluetooth round trip says nothing about its much lower capacity.
    if bluetooth(next) && !bluetooth(current) {
        return false;
    }
    if current == Path::Lan && matches!(next, Path::PeerWifi | Path::WifiDirect | Path::Hotspot) {
        return sample <= rtt + rtt / 10 + Duration::from_millis(1);
    }
    sample < rtt - rtt / 5
}

pub(crate) async fn accept(
    directory: &Directory,
    peer: PeerId,
    kind: Path,
    endpoint: Endpoint,
    conn: Connection,
    mut tx: SendStream,
    mut rx: RecvStream,
) -> Result<()> {
    let mut key = [0; 32];
    rx.read_exact(&mut key).await?;
    let route = directory.lookup(&key, peer)?;
    tx.write_all(&[0]).await?;
    for index in 0..3 {
        let payload = conn.read_datagram().await?;
        if payload.len() != PROBE || payload.iter().any(|b| *b != index) {
            return Err(Error::Denied);
        }
        conn.send_datagram(payload)?;
    }
    expect(&mut rx, 1).await?;
    if route.stop.is_cancelled() {
        return Err(Error::Closed);
    }
    tx.write_all(&[1]).await?;
    route.install(
        Channel {
            conn,
            tx,
            rx,
            _endpoint: endpoint,
        },
        kind,
    );
    Ok(())
}

async fn expect(rx: &mut RecvStream, byte: u8) -> Result<()> {
    let mut value = [0];
    rx.read_exact(&mut value).await?;
    if value[0] != byte {
        return Err(Error::Denied);
    }
    Ok(())
}

// Outer QUIC datagrams may be smaller than an inner QUIC packet. Send at
// most two fragments, keeping no history beyond the current incomplete pair.
const CHUNK: usize = 1080;
struct Channel {
    conn: Connection,
    tx: SendStream,
    rx: RecvStream,
    _endpoint: Endpoint,
}
impl Channel {
    async fn run(
        mut self,
        client: bool,
        mut outgoing: mpsc::Receiver<Bytes>,
        inbound: mpsc::Sender<Packet>,
        addr: SocketAddr,
    ) {
        let conn = &self.conn;
        let transmit = async {
            let mut seq = 0u32;
            while let Some(packet) = outgoing.recv().await {
                seq = seq.wrapping_add(1);
                for (i, part) in packet.chunks(CHUNK).enumerate() {
                    let mut frame = Vec::with_capacity(5 + part.len());
                    frame.extend_from_slice(&seq.to_be_bytes());
                    frame.push(if packet.len() <= CHUNK {
                        0
                    } else {
                        i as u8 + 1
                    });
                    frame.extend_from_slice(part);
                    if conn.send_datagram_wait(frame.into()).await.is_err() {
                        return;
                    }
                }
            }
        };
        let receive = async {
            let mut first = None;
            while let Ok(frame) = conn.read_datagram().await {
                if !(6..=CHUNK + 5).contains(&frame.len()) {
                    continue;
                }
                let seq = &frame[..4];
                let packet = match frame[4] {
                    0 => frame.slice(5..),
                    1 if frame.len() == CHUNK + 5 => {
                        first = Some(frame);
                        continue;
                    }
                    2 => {
                        let Some(head) = first.take() else { continue };
                        if &head[..4] != seq {
                            continue;
                        }
                        Bytes::from([&head[5..], &frame[5..]].concat())
                    }
                    _ => continue,
                };
                let _ = inbound.try_send((addr, packet));
            }
        };
        let health = async {
            while conn.close_reason().is_none() {
                if client {
                    sleep(Duration::from_secs(2)).await;
                    timeout(Duration::from_secs(3), async {
                        self.tx.write_all(&[3]).await?;
                        expect(&mut self.rx, 3).await
                    })
                    .await
                    .map_err(|_| Error::Timeout)??;
                } else {
                    timeout(Duration::from_secs(6), async {
                        expect(&mut self.rx, 3).await?;
                        self.tx.write_all(&[3]).await?;
                        Ok::<(), Error>(())
                    })
                    .await
                    .map_err(|_| Error::Timeout)??;
                }
            }
            Ok::<_, Error>(())
        };
        tokio::select! {
            _ = transmit => {},
            _ = receive => {},
            _ = health => {},
        }
        self.conn.close(0u32.into(), b"path closed");
    }
}

impl Session {
    pub fn path(&self) -> Path {
        self.route.as_ref().map(|r| r.kind()).unwrap_or(Path::Lan)
    }

    /// Probe an additional native packet link. A successful switch preserves this
    /// session, including streams already open in both directions.
    pub async fn try_upgrade(&self, link: &crate::DirectLink) -> Result<bool> {
        let route = self.route.as_ref().ok_or(Error::WrongRole)?;
        if !route.client
            || link.host
            || matches!(link.kind(), Path::Lan | Path::Bluetooth)
            || self.path() == link.kind()
        {
            return Ok(false);
        }
        timeout(SETUP, async {
            let (ep, conn, _) = link.handshake(self.peer()).await?;
            route.offer(&self.connection, ep, conn, link.kind()).await
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    /// Keep a platform adapter alive until its selected path fails or is superseded.
    pub async fn hold_upgrade(&self, link: &crate::DirectLink) -> Result<()> {
        if self.try_upgrade(link).await?
            && let Some(route) = &self.route
        {
            let token = route
                .active
                .lock()
                .unwrap()
                .as_ref()
                .filter(|p| p.kind == link.kind())
                .map(|p| p._cancel.token().clone());
            if let Some(token) = token {
                tokio::select! {_=token.cancelled()=>{},_=self.connection.closed()=>{}}
            }
        }
        Ok(())
    }

    pub(crate) fn watch_lan(&mut self, device: Nearby) {
        let Some(route) = &self.route else { return };
        let weak = Arc::downgrade(route);
        let stop = route.stop.child_token();
        self.discovery = Some(stop.clone().drop_guard());
        let original = self.connection.clone();
        tokio::spawn(async move {
            let work = async {
                loop {
                    let Some(r) = weak.upgrade() else { return };
                    if r.kind() != Path::Lan && r.socket.kind != Path::Lan {
                        // A discovery attempt may finish after the application drops its session.
                        let name = r.name.clone();
                        let peer = r.peer;
                        drop(r);
                        if let Ok((ep, conn, _)) = device.lan(&name, peer, None).await
                            && let Some(r) = weak.upgrade()
                        {
                            let _ = timeout(SETUP, r.offer(&original, ep, conn, Path::Lan)).await;
                        }
                    } else {
                        drop(r);
                    }
                    sleep(RETRY).await;
                }
            };
            tokio::select! {_=stop.cancelled()=>{},_=original.closed()=>{},_=work=>{}}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preference_requires_a_meaningful_improvement() {
        let ms = Duration::from_millis;
        assert!(better(Path::Bluetooth, ms(55), Path::Lan, ms(5)));
        assert!(!better(Path::PeerWifi, ms(20), Path::Lan, ms(18)));
        assert!(better(Path::Lan, ms(10), Path::PeerWifi, ms(10)));
        assert!(!better(Path::Lan, ms(5), Path::PeerWifi, ms(25)));
        assert!(better(Path::Bluetooth, ms(55), Path::L2cap, ms(20)));
        assert!(!better(Path::WifiDirect, ms(55), Path::L2cap, ms(5)));
    }
}
