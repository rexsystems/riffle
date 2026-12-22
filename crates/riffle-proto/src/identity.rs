//! Long-lived X25519 identity of one computer.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fmt, fs, path::Path};

/// Public half of an identity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey(pub [u8; 32]);

impl PublicKey {
    /// Short name for a key: enough to recognise a computer whose address has
    /// changed. Never used to authenticate it, the full key is.
    pub fn id(&self) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, &self.0);
        hex(&digest.as_ref()[..8])
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.id())
    }
}

impl From<PublicKey> for String {
    fn from(k: PublicKey) -> String {
        hex(&k.0)
    }
}

impl TryFrom<String> for PublicKey {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        unhex(&s).map(PublicKey).ok_or_else(|| "not a 32 byte hex key".into())
    }
}

#[derive(Clone)]
pub struct Identity {
    pub(crate) private: [u8; 32],
    pub public: PublicKey,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    private: PublicKey,
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let pair = snow::Builder::new(crate::secure::SESSION_PATTERN.parse()?).generate_keypair()?;
        Ok(Self {
            private: pair.private.as_slice().try_into()?,
            public: PublicKey(pair.public.as_slice().try_into()?),
        })
    }

    /// Reads the identity, creating it on first use. The file holds the private
    /// key, so only the current user may read it.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let s: Stored = serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display()))?;
            return Ok(Self { private: s.private.0, public: s.public });
        }
        let id = Self::generate()?;
        let text = serde_json::to_string_pretty(&Stored { private: PublicKey(id.private), public: id.public })?;
        write_private(path, text.as_bytes())?;
        Ok(id)
    }
}

/// Replaces a file in one step, readable by the current user only.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("path has no folder")?;
    fs::create_dir_all(dir)?;
    // Unique per writer: the app and the host may save at the same moment.
    let tmp = path.with_extension(format!("tmp{}", rand::random::<u32>()));
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut file = open.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let moved = fs::rename(&tmp, path);
    if moved.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    moved.with_context(|| format!("writing {}", path.display()))?;
    ensure!(path.exists());
    Ok(())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("riffle-id-{}", rand::random::<u64>()));
        let path = dir.join("identity.json");
        let a = Identity::load_or_create(&path).unwrap();
        let b = Identity::load_or_create(&path).unwrap();
        assert_eq!(a.public, b.public);
        assert_eq!(a.private, b.private);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_keys() {
        assert!(PublicKey::try_from("zz".to_string()).is_err());
        assert!(PublicKey::try_from("é".repeat(32)).is_err());
    }
}
