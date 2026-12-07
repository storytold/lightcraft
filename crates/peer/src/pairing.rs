//! Pairing two computers: after the handshake, both show the same 6-digit code and their owners confirm it
//! matches.
//!
//! The code comes from the handshake's hash and two random nonces, one per side. The responder commits to
//! its nonce (sends its hash) before it sees the initiator's, and reveals it after: a machine in the
//! middle, which runs one handshake with each side, can't choose keys or nonces after the fact to make the
//! two codes match, so it succeeds once in a million tries, and each try needs both owners to confirm a
//! code (Vaudenay, CRYPTO 2005; ZRTP, RFC 6189 §4.4.1.1).
//!
//! ```text
//! responder → initiator   commit  C = SHA-256("lc-commit" ‖ h ‖ Nr)
//! initiator → responder   nonce   Ni
//! responder → initiator   reveal  Nr            (the initiator checks C)
//! both                    code  = HKDF-SHA256(h ‖ Ni ‖ Nr, info "lightcraft-sync/1 sas") → 20 bits → 000 000–999 999
//! both                    confirm (each owner's yes or no; both yes, or no pairing)
//! ```

use std::io::{Read, Write};
use std::time::Duration;

use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::channel::Channel;
use crate::{PeerError, Result, hex, unhex};

const COMMIT: &[u8] = b"lc-commit";
const SAS_INFO: &[u8] = b"lightcraft-sync/1 sas";
/// How long an owner has to compare the codes and say yes.
pub const CONFIRM_TIME: Duration = Duration::from_secs(120);

/// The code both screens show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code(pub u32);

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:03} {:03}", self.0 / 1000, self.0 % 1000)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
enum Msg {
    Commit { c: String },
    Nonce { n: String },
    Reveal { n: String },
    Confirm { accept: bool },
}

fn nonce() -> Result<[u8; 32]> {
    let mut n = [0u8; 32];
    getrandom::fill(&mut n).map_err(|e| PeerError::Key(e.to_string()))?;
    Ok(n)
}

fn commitment(hash: &[u8], nr: &[u8]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(COMMIT);
    h.update(hash);
    h.update(nr);
    h.finalize().to_vec()
}

/// The code for a handshake hash and the two nonces.
pub fn code(hash: &[u8], ni: &[u8], nr: &[u8]) -> Code {
    let ikm = [hash, ni, nr].concat();
    let mut out = [0u8; 4];
    // (4 bytes are far within what HKDF-SHA256 can give)
    let _ = Hkdf::<Sha256>::new(None, &ikm).expand(SAS_INFO, &mut out);
    Code((u32::from_be_bytes(out) & 0x000f_ffff) % 1_000_000)
}

fn nonce_of(s: &str) -> Result<Vec<u8>> {
    unhex(s).filter(|n| n.len() == 32).ok_or_else(|| PeerError::Protocol("a bad nonce".into()))
}

/// The initiator's side: the code to show.
pub fn as_initiator<S: Read + Write>(ch: &mut Channel<S>) -> Result<Code> {
    let Msg::Commit { c } = ch.recv_json()? else { return Err(PeerError::Protocol("expected a commitment".into())) };
    let c = unhex(&c).ok_or_else(|| PeerError::Protocol("a bad commitment".into()))?;
    let ni = nonce()?;
    ch.send_json(&Msg::Nonce { n: hex(&ni) })?;
    let Msg::Reveal { n } = ch.recv_json()? else { return Err(PeerError::Protocol("expected a nonce".into())) };
    let nr = nonce_of(&n)?;
    if commitment(ch.handshake_hash(), &nr) != c {
        return Err(PeerError::Protocol("the other computer's nonce isn't the one it committed to".into()));
    }
    Ok(code(ch.handshake_hash(), &ni, &nr))
}

/// The responder's side: the code to show.
pub fn as_responder<S: Read + Write>(ch: &mut Channel<S>) -> Result<Code> {
    let nr = nonce()?;
    ch.send_json(&Msg::Commit { c: hex(&commitment(ch.handshake_hash(), &nr)) })?;
    let Msg::Nonce { n } = ch.recv_json()? else { return Err(PeerError::Protocol("expected a nonce".into())) };
    let ni = nonce_of(&n)?;
    ch.send_json(&Msg::Reveal { n: hex(&nr) })?;
    Ok(code(ch.handshake_hash(), &ni, &nr))
}

/// Say this owner's answer and hear the other's: `Ok` only when both said yes.
pub fn confirm<S: Read + Write>(ch: &mut Channel<S>, accept: bool) -> Result<()> {
    ch.send_json(&Msg::Confirm { accept })?;
    let Msg::Confirm { accept: theirs } = ch.recv_json_within(CONFIRM_TIME)? else { return Err(PeerError::Protocol("expected an answer".into())) };
    if accept && theirs { Ok(()) } else { Err(PeerError::Refused) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::tests::{pair_of_streams, talk};
    use crate::identity::DeviceKey;

    #[test]
    fn both_honest_sides_show_the_same_code() {
        let (mut a, mut b, _, _) = talk();
        let t = std::thread::spawn(move || as_responder(&mut b).unwrap());
        let ca = as_initiator(&mut a).unwrap();
        assert_eq!(ca, t.join().unwrap());
        assert!(ca.0 < 1_000_000 && ca.to_string().len() == 7);
    }

    /// A machine in the middle runs a handshake with each side and passes the pairing messages on: the
    /// two sides end up with different handshakes, so with different codes.
    #[test]
    fn a_machine_in_the_middle_makes_the_codes_differ() {
        for _ in 0..5 {
            let (a, ma) = pair_of_streams();
            let (mb, b) = pair_of_streams();
            let (ka, kb) = (DeviceKey::generate().unwrap(), DeviceKey::generate().unwrap());
            let side_b = std::thread::spawn(move || {
                let mut ch = Channel::respond(b, &kb).unwrap();
                as_responder(&mut ch).unwrap()
            });
            let middle = std::thread::spawn(move || {
                let km = DeviceKey::generate().unwrap();
                let mut to_a = Channel::respond(ma, &km).unwrap();
                let mut to_b = Channel::initiate(mb, &km).unwrap();
                // relay each pairing message as it is
                let c = to_b.recv(CONTROL).unwrap();
                to_a.send(&c).unwrap();
                let n = to_a.recv(CONTROL).unwrap();
                to_b.send(&n).unwrap();
                let r = to_b.recv(CONTROL).unwrap();
                to_a.send(&r).unwrap();
            });
            const CONTROL: usize = crate::channel::CONTROL_MAX;
            let mut ch = Channel::initiate(a, &ka).unwrap();
            // the relayed commitment was made over B's handshake, not this one: refused here
            let on_a = as_initiator(&mut ch);
            middle.join().unwrap();
            let on_b = side_b.join().unwrap();
            assert!(on_a.is_err() || on_a.is_ok_and(|code| code != on_b));
        }
    }

    #[test]
    fn a_nonce_other_than_the_committed_one_is_refused() {
        let (mut a, mut b, _, _) = talk();
        let t = std::thread::spawn(move || {
            let nr = nonce().unwrap();
            b.send_json(&Msg::Commit { c: hex(&commitment(b.handshake_hash(), &nr)) }).unwrap();
            let _: Msg = b.recv_json().unwrap();
            // reveals another nonce than the one it committed to
            b.send_json(&Msg::Reveal { n: hex(&nonce().unwrap()) }).unwrap();
        });
        assert!(matches!(as_initiator(&mut a), Err(PeerError::Protocol(_))));
        t.join().unwrap();
    }

    #[test]
    fn one_no_is_no_pairing_on_either_side() {
        let (mut a, mut b, _, _) = talk();
        let t = std::thread::spawn(move || confirm(&mut b, false));
        assert_eq!(confirm(&mut a, true), Err(PeerError::Refused));
        assert_eq!(t.join().unwrap(), Err(PeerError::Refused));
    }
}
