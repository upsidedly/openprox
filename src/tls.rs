//! QUIC v1 with mutually authenticated TLS raw public keys (RFC 7250).
use std::{sync::Arc, time::Duration};

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use quinn::{
    TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
    client::{
        AlwaysResolvesClientRawPublicKeys,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        AlwaysResolvesServerRawPublicKeys,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};

use crate::{Nearby, PeerId, Result, identity::parse_key};

const ALPN: &[u8] = b"openprox/1";

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config
        .max_idle_timeout(Some(Duration::from_secs(10).try_into().unwrap()))
        .keep_alive_interval(Some(Duration::from_secs(3)))
        .max_concurrent_bidi_streams(2u32.into())
        .max_concurrent_uni_streams(16u32.into())
        .datagram_receive_buffer_size(Some(64 * 1024))
        .datagram_send_buffer_size(16 * 1024);
    Arc::new(config)
}

pub(crate) fn server(device: &Nearby) -> Result<quinn::ServerConfig> {
    let resolver = AlwaysResolvesServerRawPublicKeys::new(device.key.clone());
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_client_cert_verifier(Arc::new(Guest))
    .with_cert_resolver(Arc::new(resolver));
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.send_tls13_tickets = 0;
    let crypto = QuicServerConfig::try_from(tls).map_err(|_| crate::Error::Identity)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(transport());
    Ok(config)
}

pub(crate) fn client(device: &Nearby, host: PeerId) -> Result<quinn::ClientConfig> {
    let resolver = AlwaysResolvesClientRawPublicKeys::new(device.key.clone());
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(Pinned(host)))
    .with_client_cert_resolver(Arc::new(resolver));
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).map_err(|_| crate::Error::Identity)?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport());
    Ok(config)
}

pub(crate) fn peer(connection: &quinn::Connection) -> Result<PeerId> {
    let chain = connection
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or(crate::Error::Denied)?;
    chain
        .first()
        .and_then(|key| parse_key(key))
        .ok_or(crate::Error::Denied)
}

fn invalid_key() -> Error {
    Error::InvalidCertificate(rustls::CertificateError::BadSignature)
}

// rustls supplies the TLS CertificateVerify input (including the handshake
// transcript). Only the canonical Ed25519 SPKI and scheme are permitted.
macro_rules! raw_key_verifier {
    () => {
        fn requires_raw_public_keys(&self) -> bool {
            true
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }

        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, Error> {
            Err(Error::General("TLS 1.3 required".into()))
        }

        fn verify_tls13_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, Error> {
            if sig.scheme != SignatureScheme::ED25519 {
                return Err(invalid_key());
            }
            let key = parse_key(cert).ok_or_else(invalid_key)?;
            UnparsedPublicKey::new(&ED25519, key)
                .verify(msg, sig.signature())
                .map_err(|_| invalid_key())?;
            Ok(HandshakeSignatureValid::assertion())
        }
    };
}

#[derive(Debug)]
struct Pinned(PeerId);

impl ServerCertVerifier for Pinned {
    raw_key_verifier!();

    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        if !chain.is_empty() || parse_key(cert) != Some(self.0) {
            return Err(invalid_key());
        }
        Ok(ServerCertVerified::assertion())
    }
}

#[derive(Debug)]
struct Guest;

impl ClientCertVerifier for Guest {
    raw_key_verifier!();

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    // TLS proves key possession. Service authorization happens separately,
    // before any application stream or datagram is exposed.
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> std::result::Result<ClientCertVerified, Error> {
        if !chain.is_empty() || parse_key(cert).is_none() {
            return Err(invalid_key());
        }
        Ok(ClientCertVerified::assertion())
    }
}

fn radio_transport() -> Arc<TransportConfig> {
    let mut config = transport();
    let c = Arc::get_mut(&mut config).unwrap();
    c.max_idle_timeout(Some(super::direct::RADIO_TIMEOUT.try_into().unwrap()))
        .keep_alive_interval(Some(Duration::from_secs(10)))
        .initial_rtt(Duration::from_secs(2))
        .mtu_discovery_config(None);
    config
}

pub(crate) fn direct_client(device: &Nearby, host: PeerId) -> Result<quinn::ClientConfig> {
    let mut c = client(device, host)?;
    c.transport_config(radio_transport());
    Ok(c)
}
pub(crate) fn direct_server(device: &Nearby) -> Result<quinn::ServerConfig> {
    let mut c = server(device)?;
    c.transport_config(radio_transport());
    Ok(c)
}
