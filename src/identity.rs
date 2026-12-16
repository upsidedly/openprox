use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use aws_lc_rs::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rustls::{
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    sign::CertifiedKey,
};
use zeroize::Zeroizing;

use crate::{Error, Result};

/// A device's Ed25519 public key.
pub type PeerId = [u8; 32];

// RFC 8410 Ed25519 SubjectPublicKeyInfo with a zero unused-bit count.
const PREFIX: &[u8] = &[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0];

pub(crate) fn parse_key(bytes: &[u8]) -> Option<PeerId> {
    bytes.strip_prefix(PREFIX)?.try_into().ok()
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Identity)?;
    Ok(bytes)
}

pub(crate) fn validate(name: &str) -> Result<()> {
    if !(1..=48).contains(&name.len())
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(Error::InvalidName);
    }
    Ok(())
}

/// First-contact credential. Transfer privately, e.g. as a QR code.
/// Deliberately has no Debug or Display implementation.
pub struct Invitation {
    pub(crate) name: String,
    pub(crate) host: PeerId,
    pub(crate) token: Zeroizing<[u8; 16]>,
}

impl Invitation {
    pub fn service(&self) -> &str {
        &self.name
    }
    pub fn host(&self) -> PeerId {
        self.host
    }

    pub fn encode(&self) -> String {
        format!(
            "opx1.{}.{}.{}",
            self.name,
            B64.encode(self.host),
            B64.encode(*self.token)
        )
    }
}

impl std::str::FromStr for Invitation {
    type Err = Error;
    fn from_str(input: &str) -> Result<Self> {
        if input.len() > 120 {
            return Err(Error::InvalidInvitation);
        }
        let mut fields = input.split('.');
        let (Some("opx1"), Some(name), Some(host), Some(token), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(Error::InvalidInvitation);
        };
        validate(name)?;
        let mut key = [0; 32];
        let mut secret = Zeroizing::new([0; 16]);
        if B64.decode_slice(host, &mut key) != Ok(32)
            || B64.decode_slice(token, &mut *secret) != Ok(16)
        {
            return Err(Error::InvalidInvitation);
        }
        Ok(Self {
            name: name.into(),
            host: key,
            token: secret,
        })
    }
}

// Atomically install complete values without overwriting another process's pin or key.
fn install(path: &Path, data: &[u8]) -> Result<()> {
    let temp = path.with_extension(B64.encode(random::<12>()?));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        fs::hard_link(&temp, path)
    })();
    let _ = fs::remove_file(&temp);
    match result {
        Err(e) if e.kind() == ErrorKind::AlreadyExists && fs::read(path)? == data => Ok(()),
        other => Ok(other?),
    }
}

fn read_pin(path: &Path) -> Result<Option<PeerId>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes.try_into().map_err(|_| Error::Identity)?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A persistent local device. Use a separate private directory on each device.
#[derive(Clone)]
pub struct Nearby {
    pub(crate) transport: crate::Transport,
    pub(crate) key: Arc<CertifiedKey>,
    id: PeerId,
    root: PathBuf,
}

impl Nearby {
    pub fn open(directory: impl AsRef<Path>) -> Result<Self> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&directory)?;
        let root = directory.as_ref().canonicalize()?;
        let path = root.join("identity.pk8");
        if !path.try_exists()? {
            let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| Error::Identity)?;
            install(&path, key.as_ref())?;
        }
        let bytes = Zeroizing::new(fs::read(path)?);
        let pair = Ed25519KeyPair::from_pkcs8(&bytes).map_err(|_| Error::Identity)?;
        let id: PeerId = pair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| Error::Identity)?;
        let cert = CertificateDer::from([PREFIX, &id].concat());
        let der = PrivatePkcs8KeyDer::from(bytes.to_vec());
        let signing = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der.into())?;
        let key = Arc::new(CertifiedKey::new(vec![cert], signing));
        Ok(Self {
            key,
            id,
            root,
            transport: Default::default(),
        })
    }

    pub fn id(&self) -> PeerId {
        self.id
    }

    fn host_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("host-{name}"))
    }
    fn guest_path(&self, name: &str, id: &PeerId) -> PathBuf {
        self.root.join(format!("guest-{name}-{}", B64.encode(id)))
    }

    pub fn paired_host(&self, name: &str) -> Result<Option<PeerId>> {
        validate(name)?;
        read_pin(&self.host_path(name))
    }
    pub(crate) fn remember(&self, name: &str, host: &PeerId) -> Result<()> {
        install(&self.host_path(name), host)
    }
    pub(crate) fn authorize(&self, name: &str, guest: &PeerId) -> Result<()> {
        install(&self.guest_path(name, guest), guest)
    }
    pub(crate) fn authorized(&self, name: &str, guest: &PeerId) -> Result<bool> {
        Ok(read_pin(&self.guest_path(name, guest))?.as_ref() == Some(guest))
    }

    /// Remove a host pin. Does not terminate existing sessions.
    pub fn forget(&self, name: &str) -> Result<()> {
        validate(name)?;
        Ok(fs::remove_file(self.host_path(name))?)
    }
    /// Refuse future connections by this guest. Close live sessions separately.
    pub fn revoke(&self, name: &str, guest: &PeerId) -> Result<()> {
        validate(name)?;
        Ok(fs::remove_file(self.guest_path(name, guest))?)
    }
}
