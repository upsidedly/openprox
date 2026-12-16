use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use quinn::{Connection, Endpoint};
use subtle::ConstantTimeEq;
use tokio::{sync::mpsc, task::JoinSet, time::timeout};
use zeroize::Zeroizing;

use crate::{
    DEADLINE, Discovery, Error, Invitation, Nearby, Result, Session,
    identity::{random, validate},
    tls,
};

type Gate = Arc<Mutex<Option<(Instant, Zeroizing<[u8; 16]>)>>>;

#[derive(Clone)]
pub(crate) struct Acceptor {
    pub(crate) name: String,
    pub(crate) device: Nearby,
    directory: crate::upgrade::Directory,
    gate: Gate,
    sender: mpsc::Sender<Result<Session>>,
    pub(crate) stop: tokio_util::sync::CancellationToken,
}
impl Acceptor {
    pub(crate) fn link(&self) -> Result<crate::DirectLink> {
        crate::DirectLink::open(self.device.clone(), Some(self.clone()))
    }
}

/// Incoming LAN and direct links share the same trust records and single-use invitation.
pub struct Service {
    pub(crate) acceptor: Acceptor,
    bluetooth: bool,
    endpoint: Option<Endpoint>,
    sessions: tokio::sync::Mutex<mpsc::Receiver<Result<Session>>>,
    _discovery: Option<Discovery>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.acceptor.stop.cancel();
        if let Some(worker) = &self.worker {
            worker.abort();
        }
    }
}

impl Nearby {
    /// Create a service for platform adapters without opening a LAN port.
    pub fn direct(&self, name: &str) -> Result<Service> {
        validate(name)?;
        let (sender, sessions) = mpsc::channel(16);
        Ok(Service {
            acceptor: Acceptor {
                name: name.into(),
                device: self.clone(),
                gate: Gate::default(),
                directory: Default::default(),
                sender,
                stop: Default::default(),
            },
            bluetooth: false,
            endpoint: None,
            sessions: tokio::sync::Mutex::new(sessions),
            _discovery: None,
            worker: None,
        })
    }

    pub async fn advertise(&self, name: &str) -> Result<Service> {
        use crate::Transport::*;
        let mut service = match self.transport {
            Lan => return self.lan_service(name).await,
            Bluetooth => self.direct(name)?,
            Auto => match self.lan_service(name).await {
                Ok(s) => s,
                Err(Error::Discovery(_) | Error::Io(_)) => self.direct(name)?,
                Err(e) => return Err(e),
            },
        };
        match crate::bluetooth::start(service.acceptor.clone()).await {
            Ok(()) => service.bluetooth = true,
            Err(e) if service.endpoint.is_none() => return Err(e),
            Err(_) => {}
        }
        Ok(service)
    }

    async fn lan_service(&self, name: &str) -> Result<Service> {
        let mut service = self.listen(name, Ipv4Addr::UNSPECIFIED, 0).await?;
        service._discovery = Some(Discovery::announce(
            name,
            &self.id(),
            service.local_addr()?.port(),
        )?);
        Ok(service)
    }

    /// Bind without multicast discovery. Port zero selects an available port.
    pub async fn listen(&self, name: &str, ip: Ipv4Addr, port: u16) -> Result<Service> {
        let mut service = self.direct(name)?;
        if !ip.is_unspecified() && !crate::discovery::local(ip) {
            return Err(Error::InvalidAddress);
        }
        let addr = (ip, port).into();
        let (endpoint, switch) = if self.transport == crate::Transport::Auto {
            let (ep, s) = crate::Switch::udp(addr, Some(tls::server(self)?))?;
            (ep, Some(s))
        } else {
            (Endpoint::server(tls::server(self)?, addr)?, None)
        };
        service.worker = Some(tokio::spawn(service.acceptor.clone().serve(
            endpoint.clone(),
            DEADLINE,
            switch,
        )));
        service.endpoint = Some(endpoint);
        Ok(service)
    }
}

impl Service {
    pub fn has_bluetooth(&self) -> bool {
        self.bluetooth
    }
    pub fn discovery_id(&self) -> [u8; 16] {
        crate::discovery_id(&self.acceptor.name, &self.acceptor.device.id())
    }
    /// Attach one independently addressed BLE central.
    pub fn open_bluetooth_link(&self) -> Result<crate::DirectLink> {
        crate::DirectLink::with_kind(
            self.acceptor.device.clone(),
            Some(self.acceptor.clone()),
            crate::Path::Bluetooth,
        )
    }

    /// Attach an application-provided packet link.
    pub fn open_nearby_link(&self) -> Result<crate::DirectLink> {
        self.open_path(crate::Path::Nearby)
    }

    /// Attach a platform path. LAN uses a separate UDP socket.
    pub fn open_path(&self, kind: crate::Path) -> Result<crate::DirectLink> {
        if kind == crate::Path::Lan {
            return Err(crate::Error::InvalidAddress);
        }
        crate::DirectLink::with_kind(
            self.acceptor.device.clone(),
            Some(self.acceptor.clone()),
            kind,
        )
    }

    /// Attach one independently addressed radio peer.
    pub fn open_link(&self) -> Result<crate::DirectLink> {
        self.acceptor.link()
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.as_ref().ok_or(Error::NoLan)?.local_addr()?)
    }

    /// Issue a one-use invitation valid for two minutes, replacing any outstanding one.
    pub fn invite(&self) -> Result<Invitation> {
        let token = Zeroizing::new(random()?);
        *self.acceptor.gate.lock().unwrap() =
            Some((Instant::now() + Duration::from_secs(120), token.clone()));
        Ok(Invitation {
            name: self.acceptor.name.clone(),
            host: self.acceptor.device.id(),
            token,
        })
    }

    pub async fn accept(&self) -> Result<Session> {
        self.sessions
            .lock()
            .await
            .recv()
            .await
            .ok_or(Error::Closed)?
    }
}

impl Acceptor {
    pub(crate) async fn serve(
        self,
        endpoint: Endpoint,
        deadline: Duration,
        switch: Option<Arc<crate::Switch>>,
    ) {
        let stop = self.stop.clone();
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                _ = stop.cancelled()=>break,
                Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
                request = endpoint.accept() => {
                    let Some(request) = request else { break };
                    if jobs.len() >= 32 || !matches!(request.remote_address(), SocketAddr::V4(a) if crate::discovery::local(*a.ip())) {
                        request.refuse();
                        continue;
                    }
                    let (acceptor, endpoint, switch)=(self.clone(),endpoint.clone(),switch.clone());
                    jobs.spawn(async move {
                        let Ok(Ok(conn)) = timeout(deadline, request).await else { return };
                        let sender=acceptor.sender.clone();
                        match timeout(deadline, admit(acceptor,endpoint,conn,switch)).await {
                            Ok(Ok(Some(session))) => { let _ = sender.send(Ok(session)).await; }
                            Ok(Err(e @ (Error::Io(_) | Error::Identity))) => { let _ = sender.send(Err(e)).await; }
                            _ => {}
                        }
                    });
                }
            }
        }
    }
}

fn consume(gate: &Gate, supplied: &[u8; 16]) -> bool {
    let mut guard = gate.lock().unwrap();
    if let Some((until, token)) = guard.as_ref()
        && Instant::now() < *until
        && bool::from(token.ct_eq(supplied))
    {
        *guard = None;
        return true;
    }
    false
}

async fn admit(
    acceptor: Acceptor,
    endpoint: Endpoint,
    conn: Connection,
    switch: Option<Arc<crate::Switch>>,
) -> Result<Option<Session>> {
    let Acceptor {
        device,
        name,
        gate,
        directory,
        ..
    } = acceptor;
    let name = name.as_str();
    let peer = tls::peer(&conn)?;
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let mut len = [0];
    rx.read_exact(&mut len).await?;
    let mut hello = [0; 256];
    let size = len[0] as usize;
    rx.read_exact(&mut hello[..=size]).await?;
    if hello[size] == 2 && &hello[..size] == name.as_bytes() && device.authorized(name, &peer)? {
        let kind = switch.as_ref().map(|s| s.kind).unwrap_or(crate::Path::Lan);
        crate::upgrade::accept(&directory, peer, kind, endpoint, conn, tx, rx).await?;
        return Ok(None);
    }
    let mut secret = Zeroizing::new([0; 16]);
    if hello[size] == 1 {
        rx.read_exact(&mut *secret).await?;
    }
    let allowed = if &hello[..size] != name.as_bytes() || hello[size] > 1 {
        false
    } else if hello[size] == 1 && consume(&gate, &secret) {
        device.authorize(name, &peer)?;
        true
    } else {
        device.authorized(name, &peer)?
    };
    if !allowed {
        tx.write_all(&[1]).await?;
        let _ = tx.finish();
        let _ = tx.stopped().await;
        return Err(Error::Denied);
    }
    let route = if let Some(socket) = switch {
        let route = crate::Route::new(&conn, peer, name, socket, false)?;
        directory.register(&route);
        Some(route)
    } else {
        None
    };
    tx.write_all(&[0]).await?;
    let mut session = Session::new(endpoint, conn, peer, tx, rx);
    session.route = route;
    Ok(Some(session))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_credentials_cannot_be_redeemed() {
        let gate = Gate::default();
        let secret = [8; 16];
        *gate.lock().unwrap() = Some((
            Instant::now() - Duration::from_secs(1),
            Zeroizing::new(secret),
        ));
        assert!(!consume(&gate, &secret));
    }
}
