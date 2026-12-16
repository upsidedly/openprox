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
    pub async fn dial(_: &Nearby, _: &str, _: Option<&Invitation>, _: PeerId) -> Result<Session> {
        Err(unsupported())
    }
}

/// Bluetooth is opt-in. Explicit IPv4 addresses always select the LAN.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transport {
    #[default]
    Lan,
    Bluetooth,
    /// Advertise on available media. Try LAN discovery before Bluetooth.
    Auto,
}

mod discovery;
pub use direct::{DirectLink, MAX_PACKET};
pub use discovery::discovery_id;
mod identity;
mod service;
mod session;
mod tls;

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
pub use session::{MAX_DATAGRAM, MAX_MESSAGE, Session};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("packet must contain 1 to 1200 bytes")]
    InvalidPacket,
    #[error("invalid or out-of-order Bluetooth fragment")]
    InvalidFragment,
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
        if addr.is_none() && self.transport == Transport::Bluetooth {
            return bluetooth::dial(self, name, invite, host).await;
        }
        let (endpoint, conn) = match self.lan(name, host, addr).await {
            Ok(pair) => pair,
            Err(
                Error::Unavailable
                | Error::Discovery(_)
                | Error::Connection(quinn::ConnectionError::TimedOut)
                | Error::Io(_),
            ) if addr.is_none() && self.transport == Transport::Auto => {
                return bluetooth::dial(self, name, invite, host).await;
            }
            Err(e) => return Err(e),
        };
        self.admission(endpoint, conn, name, invite, host, DEADLINE)
            .await
    }

    async fn lan(
        &self,
        name: &str,
        host: PeerId,
        addr: Option<SocketAddr>,
    ) -> Result<(Endpoint, quinn::Connection)> {
        let targets = match addr {
            Some(SocketAddr::V4(a)) if a.port() != 0 && discovery::local(*a.ip()) => {
                vec![SocketAddr::V4(a)]
            }
            Some(_) => return Err(Error::InvalidAddress),
            None => timeout(DEADLINE, Discovery::resolve(name, &host))
                .await
                .map_err(|_| Error::Unavailable)??,
        };
        let endpoint = Endpoint::client(([0, 0, 0, 0], 0).into())?;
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
        Ok((endpoint, connection.ok_or(last)?))
    }

    pub(crate) async fn admission(
        &self,
        endpoint: Endpoint,
        conn: quinn::Connection,
        name: &str,
        invite: Option<&Invitation>,
        host: PeerId,
        deadline: Duration,
    ) -> Result<Session> {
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
        Ok(Session::new(endpoint, conn, host, tx, rx))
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
