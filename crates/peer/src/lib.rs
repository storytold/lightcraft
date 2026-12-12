//! The transport of LightCraft's local-network sync: how two computers on the same network find each
//! other, pair, and talk privately. What they say (a library's changes, its files) is the engine's.
//!
//! - [`identity`]: each computer has a key pair; its public key is its identity, shown as a fingerprint.
//!   The private key lives in the system's credential store ([`keystore`]).
//! - [`channel`]: every conversation is encrypted and mutually authenticated with the Noise protocol
//!   (`Noise_XX_25519_ChaChaPoly_BLAKE2s`): forward secrecy, and each side proves it holds its key.
//! - [`pairing`]: the first meeting. Both screens show the same 6-digit code, derived from the
//!   conversation after a commit-and-reveal step, so a machine in the middle can't choose keys that make
//!   the codes match; both owners confirm.
//! - [`peers`]: the computers paired with this one, by public key; a forgotten one is refused.
//! - [`discovery`]: DNS-SD over multicast DNS, announcing only while pairing or syncing automatically,
//!   with no lasting identity in the announcement.
//! - [`transfer`]: files sent in chunks, checked with SHA-256, resumed where a cut stopped them.
//!
//! Sources: the Noise Protocol Framework, revision 34 (Perrin, 2018); X25519, RFC 7748;
//! ChaCha20-Poly1305, RFC 8439; BLAKE2, RFC 7693; HKDF, RFC 5869; short authenticated strings with a
//! commitment, Vaudenay, *Secure Communications over Insecure Channels Based on Short Authenticated
//! Strings* (CRYPTO 2005) and ZRTP, RFC 6189 §4.4.1.1; multicast DNS and DNS-SD, RFC 6762 and RFC 6763.
//!
//! Nothing here runs in the browser: the web build has no sockets.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
pub mod channel;
#[cfg(not(target_arch = "wasm32"))]
pub mod discovery;
#[cfg(not(target_arch = "wasm32"))]
pub mod identity;
#[cfg(not(target_arch = "wasm32"))]
pub mod keystore;
#[cfg(not(target_arch = "wasm32"))]
pub mod pairing;
pub mod peers;
#[cfg(not(target_arch = "wasm32"))]
pub mod transfer;

/// What went wrong in a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerError {
    /// The other computer took too long.
    Timeout,
    /// The connection closed or failed.
    Io(String),
    /// Nothing answered at the other computer's address (LightCraft closed there, or another network).
    Unreachable,
    /// What came isn't what the protocol says (or was changed on the way).
    Protocol(String),
    /// The other computer is not paired with this one.
    UnknownPeer,
    /// The other computer was forgotten here.
    Forgotten,
    /// The other computer speaks another version of the protocol.
    Version,
    /// A message is larger than this conversation allows.
    TooLarge,
    /// The owner said no, here or there.
    Refused,
    /// This computer's key can't be read or kept.
    Key(String),
}

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PeerError::Timeout => f.write_str("the other computer took too long to answer"),
            PeerError::Io(e) => write!(f, "connection: {e}"),
            PeerError::Unreachable => f.write_str("not reachable now: is LightCraft open on it, on this network?"),
            PeerError::Protocol(e) => write!(f, "the other computer said something unexpected: {e}"),
            PeerError::UnknownPeer => f.write_str("that computer isn't paired with this one"),
            PeerError::Forgotten => f.write_str("that computer was forgotten here; pair it again to sync with it"),
            PeerError::Version => f.write_str("the other computer runs a LightCraft that syncs another way: update both"),
            PeerError::TooLarge => f.write_str("a message was larger than allowed"),
            PeerError::Refused => f.write_str("pairing was refused"),
            PeerError::Key(e) => write!(f, "this computer's key: {e}"),
        }
    }
}

impl std::error::Error for PeerError {}

impl From<std::io::Error> for PeerError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => PeerError::Timeout,
            _ => PeerError::Io(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, PeerError>;

/// Lower-case hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes from lower- or upper-case hexadecimal.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| s.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect()
}
