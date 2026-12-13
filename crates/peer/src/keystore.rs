//! Where this computer's private key is kept: the system's credential store (Keychain on macOS,
//! Credential Manager on Windows, the Secret Service on Linux and the BSDs), as RFC-0025 has every Craft
//! app keep its secrets. Never in a file of its own.
//!
//! The store is a trait so tests (and a host without a credential store) can hold the key in memory.

use std::sync::Mutex;

use crate::{PeerError, Result};

/// The keychain service name LightCraft keeps its sync key under.
pub const SERVICE: &str = "ai.storyteller.lightcraft.sync";

pub trait KeyStore: Send + Sync {
    /// The bytes kept, `None` when nothing is.
    fn load(&self) -> Result<Option<Vec<u8>>>;
    fn save(&self, secret: &[u8]) -> Result<()>;
}

/// The key in memory, for tests: gone with the process.
#[derive(Default)]
pub struct MemKeyStore(Mutex<Option<Vec<u8>>>);

impl KeyStore for MemKeyStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.0.lock().map_err(|_| PeerError::Key("store poisoned".into()))?.clone())
    }

    fn save(&self, secret: &[u8]) -> Result<()> {
        *self.0.lock().map_err(|_| PeerError::Key("store poisoned".into()))? = Some(secret.to_vec());
        Ok(())
    }
}

/// The system's credential store, entry `account` under [`SERVICE`].
pub struct SystemKeyStore {
    account: String,
}

impl SystemKeyStore {
    pub fn new(account: &str) -> SystemKeyStore {
        SystemKeyStore { account: account.into() }
    }

    fn entry(&self) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &self.account).map_err(|e| PeerError::Key(format!("no credential store on this computer: {e}")))
    }
}

impl KeyStore for SystemKeyStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        match self.entry()?.get_secret() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(PeerError::Key(e.to_string())),
        }
    }

    fn save(&self, secret: &[u8]) -> Result<()> {
        self.entry()?.set_secret(secret).map_err(|e| PeerError::Key(e.to_string()))
    }
}
