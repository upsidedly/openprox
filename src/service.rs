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

/// A listening service. Drop to stop accepting new connections.
pub struct Service {
    name: String,
    device: Nearby,
    gate: Gate,
    endpoint: Endpoint,
    sessions: tokio::sync::Mutex<mpsc::Receiver<Result<Session>>>,
    _discovery: Option<Discovery>,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Nearby {
    pub async fn advertise(&self, name: &str) -> Result<Service> {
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
        validate(name)?;
        if !ip.is_unspecified() && !crate::discovery::local(ip) {
            return Err(Error::InvalidAddress);
        }
        let endpoint = Endpoint::server(tls::server(self)?, (ip, port).into())?;
        let gate = Gate::default();
        let (sender, sessions) = mpsc::channel(16);
        let worker = tokio::spawn(serve(
            self.clone(),
            name.to_owned(),
            endpoint.clone(),
            gate.clone(),
            sender,
        ));
        Ok(Service {
            name: name.into(),
            device: self.clone(),
            gate,
            endpoint,
            sessions: tokio::sync::Mutex::new(sessions),
            _discovery: None,
            worker,
        })
    }
}

impl Service {
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.local_addr()?)
    }

    /// Issue a one-use invitation valid for two minutes, replacing any outstanding one.
    pub fn invite(&self) -> Result<Invitation> {
        let token = Zeroizing::new(random()?);
        *self.gate.lock().unwrap() =
            Some((Instant::now() + Duration::from_secs(120), token.clone()));
        Ok(Invitation {
            name: self.name.clone(),
            host: self.device.id(),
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

async fn serve(
    device: Nearby,
    name: String,
    endpoint: Endpoint,
    gate: Gate,
    sender: mpsc::Sender<Result<Session>>,
) {
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
            request = endpoint.accept() => {
                let Some(request) = request else { break };
                if jobs.len() >= 32 || !matches!(request.remote_address(), SocketAddr::V4(a) if crate::discovery::local(*a.ip())) {
                    request.refuse();
                    continue;
                }
                let (device,name,endpoint,gate,sender) = (device.clone(), name.clone(), endpoint.clone(), gate.clone(), sender.clone());
                jobs.spawn(async move {
                    let Ok(Ok(conn)) = timeout(DEADLINE, request).await else { return };
                    match timeout(DEADLINE, admit(device, &name, gate, endpoint, conn)).await {
                        Ok(Ok(session)) => { let _ = sender.send(Ok(session)).await; }
                        Ok(Err(e @ (Error::Io(_) | Error::Identity))) => { let _ = sender.send(Err(e)).await; }
                        _ => {}
                    }
                });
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
    device: Nearby,
    name: &str,
    gate: Gate,
    endpoint: Endpoint,
    conn: Connection,
) -> Result<Session> {
    let peer = tls::peer(&conn)?;
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let mut len = [0];
    rx.read_exact(&mut len).await?;
    let mut hello = [0; 256];
    let size = len[0] as usize;
    rx.read_exact(&mut hello[..=size]).await?;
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
    tx.write_all(&[0]).await?;
    Ok(Session::new(endpoint, conn, peer, tx, rx))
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
