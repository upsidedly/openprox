//! BLE GATT bearer. All cryptography and admission remain inside DirectLink.
use crate::{DirectLink, Error, Nearby, PeerId, Result, discovery_id, service::Acceptor};
use ble_peripheral_rust::{
    Peripheral, PeripheralImpl,
    gatt::{
        characteristic::Characteristic,
        peripheral_event::{
            PeripheralEvent, ReadRequestResponse, RequestResponse, WriteRequestResponse,
        },
        properties::{AttributePermission, CharacteristicProperty},
        service::Service,
    },
};
use bluest::{Adapter, Device};
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::{Uuid, uuid};

const SERVICE: Uuid = uuid!("d1775ac0-b855-4ea7-b48e-237d631e9a01");
const ID: Uuid = uuid!("d1775ac0-b855-4ea7-b48e-237d631e9a02");
const DATA: Uuid = uuid!("d1775ac0-b855-4ea7-b48e-237d631e9a03");
const DISCOVER: Duration = Duration::from_secs(20);

fn radio(e: impl std::fmt::Display) -> Error {
    Error::Radio(e.to_string())
}

fn profile() -> Service {
    use AttributePermission::*;
    use CharacteristicProperty::*;
    Service {
        uuid: SERVICE,
        primary: true,
        characteristics: vec![
            Characteristic {
                uuid: ID,
                properties: vec![Read],
                permissions: vec![Readable],
                ..Default::default()
            },
            Characteristic {
                uuid: DATA,
                properties: vec![Read, Write],
                permissions: vec![Readable, Writeable],
                ..Default::default()
            },
        ],
    }
}

struct Client {
    link: DirectLink,
    limit: u8,
    last: Instant,
}

struct Host {
    acceptor: Acceptor,
    clients: HashMap<String, Client>,
}
impl Host {
    fn expire(&mut self) {
        self.clients
            .retain(|_, c| c.last.elapsed() < Duration::from_secs(75));
    }
    fn read(&mut self, id: &str, characteristic: Uuid) -> Option<Vec<u8>> {
        match characteristic {
            ID => Some(discovery_id(&self.acceptor.name, &self.acceptor.device.id()).to_vec()),
            DATA => {
                let c = self.clients.get_mut(id)?;
                c.last = Instant::now();
                c.link.fragment(c.limit).ok()
            }
            _ => None,
        }
    }
    fn write(&mut self, id: String, value: &[u8]) -> Result<()> {
        if let &[limit @ 20..=180] = value {
            self.expire();
            if self.clients.len() >= 8 && !self.clients.contains_key(&id) {
                return Err(Error::Unavailable);
            }
            self.clients.insert(
                id,
                Client {
                    link: DirectLink::with_kind(
                        self.acceptor.device.clone(),
                        Some(self.acceptor.clone()),
                        crate::Path::Bluetooth,
                    )?,
                    limit,
                    last: Instant::now(),
                },
            );
            return Ok(());
        }
        let c = self.clients.get_mut(&id).ok_or(Error::Closed)?;
        c.last = Instant::now();
        if value.len() < 2 || value.len() > usize::from(c.limit) {
            return Err(Error::InvalidFragment);
        }
        c.link.ingest(value)
    }
}

fn respond(host: Option<&mut Host>, event: PeripheralEvent) {
    use RequestResponse::*;
    let active = host.filter(|h| !h.acceptor.stop.is_cancelled());
    match event {
        PeripheralEvent::ReadRequest {
            request,
            offset,
            responder,
        } => {
            let result = active
                .filter(|_| offset == 0)
                .and_then(|h| h.read(&request.client, request.characteristic));
            let response = if result.is_some() {
                Success
            } else {
                RequestNotSupported
            };
            let _ = responder.send(ReadRequestResponse {
                value: result.unwrap_or_default(),
                response,
            });
        }
        PeripheralEvent::WriteRequest {
            request,
            value,
            offset,
            responder,
        } => {
            let ok = offset == 0
                && request.characteristic == DATA
                && active.is_some_and(|h| h.write(request.client, &value).is_ok());
            let _ = responder.send(WriteRequestResponse {
                response: if ok { Success } else { RequestNotSupported },
            });
        }
        _ => {}
    }
}

// CoreBluetooth installs a single peripheral manager per process. Keep its
// callback receiver alive between advertisements, rejecting requests when idle.
struct Manager {
    peripheral: Peripheral,
    current: Arc<Mutex<Option<Host>>>,
    registered: bool,
}
static MANAGER: AsyncMutex<Option<Manager>> = AsyncMutex::const_new(None);
async fn manager() -> Result<Manager> {
    let (tx, mut rx) = mpsc::channel(128);
    let peripheral = Peripheral::new(tx).await.map_err(radio)?;
    let current = Arc::new(Mutex::new(None::<Host>));
    let state = current.clone();
    tokio::spawn(async move {
        let mut sweep = tokio::time::interval(Duration::from_secs(15));
        loop {
            tokio::select! {
                _=sweep.tick()=>if let Some(h)=state.lock().unwrap().as_mut(){h.expire();},
                e=rx.recv()=>match e{
                    None=>break,
                    Some(e)=>respond(state.lock().unwrap().as_mut(),e),
                }
            }
        }
    });
    Ok(Manager {
        peripheral,
        current,
        registered: false,
    })
}

pub(crate) async fn start(acceptor: Acceptor) -> Result<()> {
    let mut slot = MANAGER
        .try_lock()
        .map_err(|_| radio("Bluetooth host already active"))?;
    let adapter = Adapter::default().await.map_err(radio)?;
    timeout(Duration::from_secs(5), adapter.wait_available())
        .await
        .map_err(|_| radio("Bluetooth unavailable"))?
        .map_err(radio)?;
    if slot.is_none() {
        *slot = Some(manager().await?)
    }
    let m = slot.as_mut().unwrap();
    timeout(Duration::from_secs(5), async {
        while !m.peripheral.is_powered().await.map_err(radio)? {
            sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, Error>(())
    })
    .await
    .map_err(|_| radio("Bluetooth peripheral unavailable"))??;
    if !m.registered {
        m.peripheral.add_service(&profile()).await.map_err(radio)?;
        m.registered = true;
    }
    m.peripheral
        .start_advertising("OpenProx", &[SERVICE])
        .await
        .map_err(radio)?;
    let stop = acceptor.stop.clone();
    *m.current.lock().unwrap() = Some(Host {
        acceptor,
        clients: HashMap::new(),
    });
    tokio::spawn(async move {
        stop.cancelled().await;
        let m = slot.as_mut().unwrap();
        *m.current.lock().unwrap() = None;
        let _ = m.peripheral.stop_advertising().await;
    });
    Ok(())
}

struct Peer {
    adapter: Adapter,
    device: Device,
}
impl Drop for Peer {
    fn drop(&mut self) {
        let (adapter, device) = (self.adapter.clone(), self.device.clone());
        tokio::spawn(async move {
            let _ = adapter.disconnect_device(&device).await;
        });
    }
}

impl Peer {
    async fn probe(&self, hint: &[u8; 16]) -> Result<bluest::Characteristic> {
        self.adapter
            .connect_device(&self.device)
            .await
            .map_err(radio)?;
        for service in self
            .device
            .discover_services_with_uuid(SERVICE)
            .await
            .map_err(radio)?
        {
            let chars = service.discover_characteristics().await.map_err(radio)?;
            let mut data = None;
            let mut matched = false;
            for ch in chars {
                match ch.uuid_async().await.map_err(radio)? {
                    ID => matched = ch.read().await.map_err(radio)? == hint[..],
                    DATA => data = Some(ch),
                    _ => {}
                }
            }
            if matched && let Some(ch) = data {
                return Ok(ch);
            }
        }
        Err(Error::Unavailable)
    }
}

async fn find(hint: [u8; 16]) -> Result<(Peer, bluest::Characteristic)> {
    let adapter = Adapter::default().await.map_err(radio)?;
    adapter.wait_available().await.map_err(radio)?;
    let mut devices = adapter.discover_devices(&[SERVICE]).await.map_err(radio)?;
    while let Some(device) = devices.next().await {
        let peer = Peer {
            adapter: adapter.clone(),
            device: device.map_err(radio)?,
        };
        if let Ok(Ok(data)) = timeout(Duration::from_secs(6), peer.probe(&hint)).await {
            return Ok((peer, data));
        }
    }
    Err(Error::Unavailable)
}

async fn pump(link: &DirectLink, data: &bluest::Characteristic) -> Result<()> {
    let limit = data.max_write_len_async().await.map_err(radio)?.min(180) as u8;
    if limit < 20 {
        return Err(Error::InvalidFragment);
    }
    data.write(&[limit]).await.map_err(radio)?;
    loop {
        let frame = link.fragment(limit)?;
        if frame != [0] {
            data.write(&frame).await.map_err(radio)?;
        }
        let incoming = data.read().await.map_err(radio)?;
        link.ingest(&incoming)?;
        if incoming == [0] && frame == [0] {
            sleep(Duration::from_millis(15)).await;
        }
    }
}

pub(crate) async fn prepare(device: &Nearby, name: &str, host: PeerId) -> Result<crate::Prepared> {
    let (peer, data) = timeout(DISCOVER, find(discovery_id(name, &host)))
        .await
        .map_err(|_| Error::Unavailable)??;
    let link = Arc::new(DirectLink::with_kind(
        device.clone(),
        None,
        crate::Path::Bluetooth,
    )?);
    let io = link.clone();
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    let (failed, failure) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = stop.cancelled() => {},
            result = pump(&io,&data) => {
                let _=failed.send(result.err().unwrap_or(Error::Closed));
            },
        }
        io.close();
        drop(peer);
    });
    let path = tokio::select! {
        biased;
        err=failure=>return Err(err.unwrap_or(Error::Closed)),
        result=timeout(crate::direct::RADIO_TIMEOUT,link.handshake(host))=>result.map_err(|_|Error::Timeout)??,
    };
    Ok(crate::Prepared {
        path,
        radio: Some(guard),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn characteristic_exchange_is_scoped_to_each_central() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let service = Nearby::open(dir.path().join("host"))?.direct("demo")?;
        let inv = service.invite()?;
        let mut host = Host {
            acceptor: service.acceptor.clone(),
            clients: HashMap::new(),
        };
        let client = Nearby::open(dir.path().join("phone"))?.open_link()?;
        assert_eq!(host.read("phone", ID).unwrap(), service.discovery_id());
        assert!(host.read("phone", DATA).is_none());
        assert!(host.write("phone".into(), &[19]).is_err());
        host.write("phone".into(), &[20])?;
        host.write("other".into(), &[180])?;
        assert!(host.write("phone".into(), &[0; 21]).is_err());
        let radio = async {
            loop {
                let frame = client.fragment(20).unwrap();
                if frame != [0] {
                    host.write("phone".into(), &frame).unwrap()
                }
                let reply = host.read("phone", DATA).unwrap();
                client.ingest(&reply).unwrap();
                assert_eq!(host.read("other", DATA).unwrap(), [0]);
                tokio::task::yield_now().await;
            }
        };
        let exchange = async {
            let session = client.pair(&inv).await?;
            let peer = service.accept().await?;
            peer.send(b"verified").await?;
            assert_eq!(session.recv().await?, b"verified"[..]);
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            _=radio=>unreachable!(),
            result=timeout(Duration::from_secs(5),exchange)=>result??,
        }
        Ok(())
    }
}
