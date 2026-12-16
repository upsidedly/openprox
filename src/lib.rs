//! OpenProx v1 — direct, mutually authenticated sessions over a LAN or a direct radio link.
//!
//! Start a [Nearby] device in its own private directory. Call [Nearby::advertise]
//! and share a [Service::invite] result privately. On the second device call
//! [Nearby::pair] once, then [Nearby::connect] by name or [Nearby::follow]
//! to re-establish broken connections. See the README for the wire protocol.
#![forbid(unsafe_code)]

#[cfg(all(
    feature = "bluetooth",
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "linux"
    )
))]
mod bluetooth;
mod direct;
#[cfg(not(all(
    feature = "bluetooth",
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "linux"
    )
)))]
mod bluetooth {
    use super::*;
    fn unsupported() -> Error {
        Error::Radio("enable the bluetooth feature on a supported platform".into())
    }
    pub async fn start(_: service::Acceptor) -> Result<()> {
        Err(unsupported())
    }
    pub async fn prepare(_: &Nearby, _: &str, _: PeerId) -> Result<Prepared> {
        Err(unsupported())
    }
}

/// Bluetooth is opt-in. Explicit IPv4 addresses always select the LAN.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transport {
    #[default]
    Lan,
    Bluetooth,
    /// Race discovery, then probe faster paths during a live session.
    Auto,
}

mod discovery;
pub use direct::{DirectLink, MAX_PACKET};
pub use discovery::discovery_id;
mod identity;
mod service;
mod session;
mod tls;
mod upgrade;
#[cfg(feature = "webrtc")]
mod webrtc;
use std::sync::Arc;
pub use upgrade::Path;
use upgrade::{Route, Switch};

use discovery::Discovery;
use quinn::Endpoint;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

pub use bytes::Bytes;
pub use identity::{Invitation, Nearby, PeerId};
pub use service::Service;
pub use session::{MAX_DATAGRAM, MAX_MESSAGE, PathOffer, Session};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("packet must contain 1 to 1200 bytes")]
    InvalidPacket,
    #[error("invalid or out-of-order Bluetooth fragment")]
    InvalidFragment,
    #[error("malformed or oversized path offer")]
    InvalidOffer,
    #[error("this operation requires a client link")]
    WrongRole,
    #[error("this service has no LAN socket")]
    NoLan,
    #[error("radio unavailable: {0}")]
    Radio(String),
    #[error("expected 1–48 lowercase ASCII letters, digits or hyphens")]
    InvalidName,
    #[error("malformed OpenProx invitation")]
    InvalidInvitation,
    #[error("invalid device identity or trust record")]
    Identity,
    #[error("service has a different pinned host")]
    PinConflict,
    #[error("pair with this service first")]
    Unpaired,
    #[error("host rejected this identity or invitation")]
    Denied,
    #[error("expected an IPv4 LAN or loopback address with a nonzero port")]
    InvalidAddress,
    #[error("service discovery failed or timed out")]
    Unavailable,
    #[error("connection or authorization timed out")]
    Timeout,
    #[error("session closed")]
    Closed,
    #[error("payload exceeds the protocol limit")]
    TooLarge,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Tls(#[from] rustls::Error),
    #[error(transparent)]
    Discovery(#[from] mdns_sd::Error),
    #[error(transparent)]
    Connect(#[from] quinn::ConnectError),
    #[error(transparent)]
    Connection(#[from] quinn::ConnectionError),
    #[error(transparent)]
    Read(#[from] quinn::ReadExactError),
    #[error(transparent)]
    Write(#[from] quinn::WriteError),
    #[error(transparent)]
    Datagram(#[from] quinn::SendDatagramError),
}

type Connected = (Endpoint, quinn::Connection, Option<Arc<Switch>>);
struct Prepared {
    path: Connected,
    radio: Option<tokio_util::sync::DropGuard>,
}
const DEADLINE: Duration = Duration::from_secs(5);

impl Nearby {
    pub fn with_transport(&self, transport: Transport) -> Self {
        let mut device = self.clone();
        device.transport = transport;
        device
    }

    /// Find the invited host and remember it on success.
    pub async fn pair(&self, invite: &Invitation) -> Result<Session> {
        self.dial(&invite.name, Some(invite), None).await
    }

    /// Pair at a known address when multicast is unavailable.
    pub async fn pair_at(&self, invite: &Invitation, addr: SocketAddr) -> Result<Session> {
        self.dial(&invite.name, Some(invite), Some(addr)).await
    }

    pub async fn connect(&self, name: &str) -> Result<Session> {
        self.dial(name, None, None).await
    }

    pub async fn connect_at(&self, name: &str, addr: SocketAddr) -> Result<Session> {
        self.dial(name, None, Some(addr)).await
    }

    pub(crate) fn expected_host(&self, name: &str, invite: Option<&Invitation>) -> Result<PeerId> {
        match (self.paired_host(name)?, invite) {
            (Some(id), Some(inv)) if id != inv.host => Err(Error::PinConflict),
            (_, Some(inv)) => Ok(inv.host),
            (Some(id), None) => Ok(id),
            (None, None) => Err(Error::Unpaired),
        }
    }

    async fn dial(
        &self,
        name: &str,
        invite: Option<&Invitation>,
        addr: Option<SocketAddr>,
    ) -> Result<Session> {
        let host = self.expected_host(name, invite)?;
        let prepared = if addr.is_some() || self.transport == Transport::Lan {
            Prepared {
                path: self.lan(name, host, addr).await?,
                radio: None,
            }
        } else if self.transport == Transport::Bluetooth {
            bluetooth::prepare(self, name, host).await?
        } else {
            self.automatic(name, host).await?
        };
        let deadline = if prepared.radio.is_some() {
            direct::RADIO_TIMEOUT
        } else {
            DEADLINE
        };
        let mut session = self
            .admission(prepared.path, name, invite, host, deadline)
            .await?;
        session.radio = prepared.radio;
        if session.radio.is_some() && self.transport == Transport::Auto {
            session.watch_lan(self.clone());
        }
        Ok(session)
    }

    // Give direct discovery a short head start. Only the winner of the
    // authenticated handshake receives the invitation.
    async fn automatic(&self, name: &str, host: PeerId) -> Result<Prepared> {
        let mut ble = std::pin::pin!(bluetooth::prepare(self, name, host));
        let mut lan = std::pin::pin!(async {
            sleep(Duration::from_millis(150)).await;
            self.lan(name, host, None)
                .await
                .map(|path| Prepared { path, radio: None })
        });
        tokio::select! {
            biased;
            result = &mut ble => match result {
                Ok(r) => Ok(r),
                Err(_) => lan.await,
            },
            result = &mut lan => match result {
                Ok(r) => Ok(r),
                Err(err) => ble.await.or(Err(err)),
            },
        }
    }

    async fn lan(&self, name: &str, host: PeerId, addr: Option<SocketAddr>) -> Result<Connected> {
        let targets = match addr {
            Some(SocketAddr::V4(a)) if a.port() != 0 && discovery::local(*a.ip()) => {
                vec![SocketAddr::V4(a)]
            }
            Some(_) => return Err(Error::InvalidAddress),
            None => timeout(DEADLINE, Discovery::resolve(name, &host))
                .await
                .map_err(|_| Error::Unavailable)??,
        };
        let bind = ([0, 0, 0, 0], 0).into();
        let (endpoint, switch) = if self.transport == Transport::Auto && addr.is_none() {
            let (ep, s) = Switch::udp(bind, None)?;
            (ep, Some(s))
        } else {
            (Endpoint::client(bind)?, None)
        };
        let config = tls::client(self, host)?;
        // Race addresses only through TLS. Submit the single-use credential once.
        let mut attempts = JoinSet::new();
        for target in targets {
            let pending = endpoint.connect_with(config.clone(), target, "openprox.local")?;
            attempts.spawn(pending);
        }
        let mut last = Error::Unavailable;
        let mut connection = None;
        while let Some(attempt) = attempts.join_next().await {
            match attempt {
                Ok(Ok(conn)) => {
                    connection = Some(conn);
                    break;
                }
                Ok(Err(e)) => last = e.into(),
                Err(_) => last = Error::Closed,
            }
        }
        drop(attempts);
        Ok((endpoint, connection.ok_or(last)?, switch))
    }

    pub(crate) async fn admission(
        &self,
        path: Connected,
        name: &str,
        invite: Option<&Invitation>,
        host: PeerId,
        deadline: Duration,
    ) -> Result<Session> {
        let (endpoint, conn, switch) = path;
        let (tx, rx) = timeout(deadline, async {
            let (mut tx, mut rx) = conn.open_bi().await?;
            tx.write_all(&[name.len() as u8]).await?;
            tx.write_all(name.as_bytes()).await?;
            tx.write_all(&[u8::from(invite.is_some())]).await?;
            if let Some(inv) = invite {
                tx.write_all(&*inv.token).await?;
            }
            let mut reply = [0];
            rx.read_exact(&mut reply).await?;
            if reply != [0] {
                return Err(Error::Denied);
            }
            Ok((tx, rx))
        })
        .await
        .map_err(|_| Error::Timeout)??;
        if invite.is_some() {
            self.remember(name, &host)?;
        }
        let mut session = Session::new(endpoint, conn, host, tx, rx);
        if let Some(socket) = switch {
            session.route = Some(Route::new(&session.connection, host, name, socket, true)?);
        }
        Ok(session)
    }

    /// Re-discover and reconnect after each disconnect. No messages are replayed.
    /// The stream stops when dropped. Permanent local errors and denials are surfaced.
    pub fn follow(&self, name: &str) -> impl futures_util::Stream<Item = Result<Session>> + use<> {
        self.reconnect(name, None)
    }

    /// As follow, using a fixed destination without multicast discovery.
    pub fn follow_at(
        &self,
        name: &str,
        address: SocketAddr,
    ) -> impl futures_util::Stream<Item = Result<Session>> + use<> {
        self.reconnect(name, Some(address))
    }

    fn reconnect(
        &self,
        name: &str,
        address: Option<SocketAddr>,
    ) -> impl futures_util::Stream<Item = Result<Session>> + use<> {
        let device = self.clone();
        let name = name.to_owned();
        futures_util::stream::unfold(
            Some((device, name, None::<quinn::Connection>)),
            move |state| async move {
                let (device, name, previous) = state?;
                if let Some(previous) = previous {
                    previous.closed().await;
                }
                let mut delay = Duration::from_millis(100);
                loop {
                    match device.dial(&name, None, address).await {
                        Ok(session) => {
                            let conn = session.connection.clone();
                            return Some((Ok(session), Some((device, name, Some(conn)))));
                        }
                        Err(
                            Error::Unavailable
                            | Error::Timeout
                            | Error::Connection(_)
                            | Error::Discovery(_)
                            | Error::Read(_)
                            | Error::Write(_),
                        ) => {
                            sleep(delay).await;
                            delay = (delay * 2).min(Duration::from_secs(3));
                        }
                        Err(error) => return Some((Err(error), None)),
                    }
                }
            },
        )
    }
}
