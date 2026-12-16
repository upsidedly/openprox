use std::net::{Ipv4Addr, SocketAddr};

use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::{Error, PeerId, Result};

const TYPE: &str = "_openprox._udp.local.";

pub(crate) struct Discovery(ServiceDaemon);

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

// Avoid broadcasting the invitation, service name or long-term device key.
// This is a stable lookup hint, never an authorization decision.
fn hint(name: &str, key: &PeerId) -> String {
    let hash = digest(&SHA256, &[key.as_slice(), name.as_bytes()].concat());
    B64.encode(&hash.as_ref()[..16])
}

pub(crate) fn local(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

impl Discovery {
    pub fn announce(name: &str, key: &PeerId, port: u16) -> Result<Self> {
        let daemon = Self(ServiceDaemon::new()?);
        let id = hint(name, key);
        let props = [("v", "1"), ("id", id.as_str())];
        let instance = format!("opx-{port}-{}", &id[..8]);
        let info = ServiceInfo::new(
            TYPE,
            &instance,
            &format!("opx-{port}.local."),
            "",
            port,
            &props[..],
        )?
        .enable_addr_auto();
        daemon.0.register(info)?;
        Ok(daemon)
    }

    pub async fn resolve(name: &str, key: &PeerId) -> Result<Vec<SocketAddr>> {
        let daemon = Self(ServiceDaemon::new()?);
        let events = daemon.0.browse(TYPE)?;
        let id = hint(name, key);
        while let Ok(event) = events.recv_async().await {
            if let ServiceEvent::ServiceResolved(info) = event {
                if info.get_property_val_str("v") != Some("1")
                    || info.get_property_val_str("id") != Some(id.as_str())
                    || info.port == 0
                {
                    continue;
                }
                let addresses: Vec<_> = info
                    .get_addresses_v4()
                    .into_iter()
                    .filter(|ip| local(*ip) && !ip.is_loopback())
                    .take(8)
                    .map(|ip| SocketAddr::from((ip, info.port)))
                    .collect();
                if !addresses.is_empty() {
                    return Ok(addresses);
                }
            }
        }
        Err(Error::Unavailable)
    }
}
