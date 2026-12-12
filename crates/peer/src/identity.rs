//! A computer's identity: an X25519 key pair. The public key names it to the computers it pairs with;
//! its fingerprint (SHA-256 of the public key, 16 base-32 characters) is what people compare.

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::keystore::KeyStore;
use crate::{PeerError, Result};

/// The Noise protocol every conversation uses.
pub const NOISE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

/// This computer's key pair. The private half is wiped from memory when dropped.
pub struct DeviceKey {
    private: Zeroizing<Vec<u8>>,
    public: [u8; 32],
}

impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceKey({})", fingerprint(&self.public))
    }
}

impl DeviceKey {
    /// A new key pair.
    pub fn generate() -> Result<DeviceKey> {
        let params = NOISE.parse().map_err(|e| PeerError::Key(format!("{e:?}")))?;
        let kp = snow::Builder::new(params).generate_keypair().map_err(|e| PeerError::Key(e.to_string()))?;
        let public: [u8; 32] = kp.public.as_slice().try_into().map_err(|_| PeerError::Key("not an X25519 key".into()))?;
        Ok(DeviceKey { private: Zeroizing::new(kp.private), public })
    }

    /// The key kept in `store`, or a new one kept there now.
    pub fn load_or_create(store: &dyn KeyStore) -> Result<DeviceKey> {
        if let Some(bytes) = store.load()? {
            let bytes = Zeroizing::new(bytes);
            if bytes.len() == 64 {
                let public: [u8; 32] = bytes[32..].try_into().map_err(|_| PeerError::Key("damaged".into()))?;
                return Ok(DeviceKey { private: Zeroizing::new(bytes[..32].to_vec()), public });
            }
            return Err(PeerError::Key("the stored key is damaged".into()));
        }
        let key = DeviceKey::generate()?;
        let mut both = Zeroizing::new(key.private.to_vec());
        both.extend_from_slice(&key.public);
        store.save(&both)?;
        Ok(key)
    }

    pub fn public(&self) -> &[u8; 32] {
        &self.public
    }

    pub(crate) fn private(&self) -> &[u8] {
        &self.private
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }
}

/// A public key's fingerprint: the first 80 bits of its SHA-256, in base 32 (RFC 4648 letters and digits
/// 2–7), as four groups of four (`K7Q2 9XMD …`, without 0, 1, 8 or 9 to misread).
pub fn fingerprint(public: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let digest = Sha256::digest(public);
    let mut bits: u128 = 0;
    for b in &digest[..10] {
        bits = (bits << 8) | u128::from(*b);
    }
    let mut out = String::new();
    for i in 0..16 {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        let idx = ((bits >> (75 - 5 * i)) & 31) as usize;
        out.push(char::from(ALPHABET[idx]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::MemKeyStore;

    #[test]
    fn the_key_kept_is_the_key_read_back() {
        let store = MemKeyStore::default();
        let a = DeviceKey::load_or_create(&store).unwrap();
        let b = DeviceKey::load_or_create(&store).unwrap();
        assert_eq!(a.public(), b.public());
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(a.public(), DeviceKey::generate().unwrap().public(), "another key is another identity");
    }
}
