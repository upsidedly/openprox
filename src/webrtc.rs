//! WebRTC data channels as a packet path. Offers and answers travel over the
//! authenticated session, so no signaling server is involved. ICE servers are
//! optional. Without them only directly reachable host addresses are offered.
use crate::{
    DirectLink, Error, Nearby, Path, PathOffer, Result, Service, Session, service::Acceptor,
};
use std::{sync::Arc, time::Duration};
use tokio::{sync::oneshot, task::JoinSet, time::timeout};
use tokio_util::sync::CancellationToken;
use webrtc::{
    api::APIBuilder,
    data_channel::{
        RTCDataChannel, data_channel_init::RTCDataChannelInit,
        data_channel_message::DataChannelMessage,
    },
    ice_transport::ice_server::RTCIceServer,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
};

const SETUP: Duration = Duration::from_secs(15);
// Beyond this the channel is congested. Drop packets as a socket would.
const BACKLOG: usize = 256 * 1024;

fn failed(e: webrtc::Error) -> Error {
    Error::Radio(format!("WebRTC: {e}"))
}

/// Closing is asynchronous, so dropping a cancelled operation spawns it.
struct Peer {
    pc: Arc<RTCPeerConnection>,
    lost: CancellationToken,
}
impl Drop for Peer {
    fn drop(&mut self) {
        let pc = self.pc.clone();
        tokio::spawn(async move { pc.close().await });
    }
}

impl Peer {
    async fn new(ice: &[String]) -> Result<Self> {
        let ice_servers = match ice {
            [] => vec![],
            urls => vec![RTCIceServer {
                urls: urls.to_vec(),
                ..Default::default()
            }],
        };
        let config = RTCConfiguration {
            ice_servers,
            ..Default::default()
        };
        let pc = APIBuilder::new()
            .build()
            .new_peer_connection(config)
            .await
            .map_err(failed)?;
        let lost = CancellationToken::new();
        let signal = lost.clone();
        pc.on_peer_connection_state_change(Box::new(move |state| {
            use RTCPeerConnectionState::*;
            if matches!(state, Disconnected | Failed | Closed) {
                signal.cancel();
            }
            Box::pin(async {})
        }));
        Ok(Self {
            pc: Arc::new(pc),
            lost,
        })
    }

    /// Wait for every candidate, giving a single self-contained description.
    async fn describe(&self, local: RTCSessionDescription) -> Result<String> {
        let mut gathered = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(local).await.map_err(failed)?;
        let _ = timeout(Duration::from_secs(5), gathered.recv()).await;
        let local = self.pc.local_description().await;
        Ok(local.ok_or(Error::InvalidOffer)?.sdp)
    }

    async fn run(&self, channel: Arc<RTCDataChannel>, link: &DirectLink) {
        let send = async {
            while let Ok(packet) = link.pull().await {
                if channel.buffered_amount().await <= BACKLOG
                    && channel.send(&packet).await.is_err()
                {
                    break;
                }
            }
        };
        tokio::select! { _ = self.lost.cancelled() => {}, _ = send => {} }
    }
}

// Closures retain a weak link. The peer connection must not keep it alive.
fn attach(channel: &RTCDataChannel, link: &Arc<DirectLink>, lost: &CancellationToken) {
    let link = Arc::downgrade(link);
    channel.on_message(Box::new(move |message: DataChannelMessage| {
        if let Some(link) = link.upgrade() {
            let _ = link.push(&message.data);
        }
        Box::pin(async {})
    }));
    let lost = lost.clone();
    channel.on_close(Box::new(move || {
        lost.cancel();
        Box::pin(async {})
    }));
}

fn on_open(channel: &RTCDataChannel) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    channel.on_open(Box::new(move || {
        let _ = tx.send(());
        Box::pin(async {})
    }));
    rx
}

async fn within<T>(rx: oneshot::Receiver<T>) -> Result<T> {
    timeout(SETUP, rx)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Closed)
}

impl Nearby {
    /// Offer a WebRTC path for a live client session. Returns when the path is
    /// rejected, lost or replaced. Cancel the future to withdraw the path. The
    /// host must be running [Service::serve_webrtc]. `ice` lists STUN URLs.
    pub async fn hold_webrtc(&self, session: &Session, ice: &[String]) -> Result<()> {
        let peer = Peer::new(ice).await?;
        let options = RTCDataChannelInit {
            ordered: Some(false),
            max_retransmits: Some(0),
            ..Default::default()
        };
        let channel = peer
            .pc
            .create_data_channel("openprox", Some(options))
            .await
            .map_err(failed)?;
        let link = Arc::new(self.open_path(Path::WebRtc)?);
        attach(&channel, &link, &peer.lost);
        let open = on_open(&channel);
        let offer = peer.pc.create_offer(None).await.map_err(failed)?;
        let offer = peer.describe(offer).await?;
        let answer = session.request_path("webrtc", offer.as_bytes()).await?;
        let answer = String::from_utf8(answer).map_err(|_| Error::InvalidOffer)?;
        let answer = RTCSessionDescription::answer(answer).map_err(failed)?;
        peer.pc
            .set_remote_description(answer)
            .await
            .map_err(failed)?;
        within(open).await?;
        tokio::select! {
            _ = peer.run(channel, &link) => Ok(()),
            r = session.hold_upgrade(&link) => r,
        }
    }
}

impl Service {
    /// Accept one offer whose kind is "webrtc" and carry it until it closes.
    pub async fn answer_webrtc(&self, offer: PathOffer, ice: &[String]) -> Result<()> {
        answer(self.acceptor.clone(), offer, ice.to_vec()).await
    }

    /// Answer this session's WebRTC offers until it closes. Other media are declined.
    pub async fn serve_webrtc(&self, session: &Session, ice: &[String]) -> Result<()> {
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                offer = session.next_offer() => {
                    let offer = offer?;
                    if offer.kind() == "webrtc" {
                        // The newest offer replaces any earlier data channel.
                        jobs.abort_all();
                        jobs.spawn(answer(self.acceptor.clone(), offer, ice.to_vec()));
                    }
                }
                Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
            }
        }
    }
}

async fn answer(acceptor: Acceptor, offer: PathOffer, ice: Vec<String>) -> Result<()> {
    if offer.kind() != "webrtc" {
        return Err(Error::InvalidOffer);
    }
    let sdp = String::from_utf8(offer.body().to_vec()).map_err(|_| Error::InvalidOffer)?;
    let remote = RTCSessionDescription::offer(sdp).map_err(failed)?;
    let peer = Peer::new(&ice).await?;
    let link = Arc::new(DirectLink::with_kind(
        acceptor.device.clone(),
        Some(acceptor),
        Path::WebRtc,
    )?);
    let (tx, rx) = oneshot::channel();
    let slot = std::sync::Mutex::new(Some(tx));
    let (weak, lost) = (Arc::downgrade(&link), peer.lost.clone());
    peer.pc
        .on_data_channel(Box::new(move |channel: Arc<RTCDataChannel>| {
            if let (Some(tx), Some(link)) = (slot.lock().unwrap().take(), weak.upgrade()) {
                attach(&channel, &link, &lost);
                let open = on_open(&channel);
                let _ = tx.send((channel, open));
            }
            Box::pin(async {})
        }));
    peer.pc
        .set_remote_description(remote)
        .await
        .map_err(failed)?;
    let answer = peer.pc.create_answer(None).await.map_err(failed)?;
    let answer = peer.describe(answer).await?;
    offer.answer(answer.as_bytes()).await?;
    let (channel, open) = within(rx).await?;
    within(open).await?;
    peer.run(channel, &link).await;
    Ok(())
}
