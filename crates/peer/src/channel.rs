//! An encrypted, mutually authenticated conversation over any byte stream (a TCP connection), with the
//! Noise protocol's XX pattern: each side proves it holds its static key, both ephemeral keys give forward
//! secrecy. The prologue binds the protocol and its version, so another version can't be talked into this
//! one.
//!
//! On the wire every Noise message is a frame: a 2-byte big-endian length, then the message. An application
//! message spans as many frames as it needs; its first frame starts with its total length (4 bytes, big
//! endian). Every frame must arrive within a deadline and every message keeps under a size the caller
//! chooses, so a slow or hostile peer can hold a conversation only so long and can't make it buffer much.

use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::identity::{DeviceKey, NOISE};
use crate::{PeerError, Result};

/// Binds every conversation to this protocol and its version.
pub const PROLOGUE: &[u8] = b"lightcraft-sync/1";
/// The largest Noise message.
const MAX_FRAME: usize = 65_535;
/// The authentication tag ChaChaPoly adds.
const TAG: usize = 16;
/// Plain bytes a frame carries.
const CHUNK: usize = MAX_FRAME - TAG;
/// The largest control message (JSON).
pub const CONTROL_MAX: usize = 64 << 10;
/// The largest data message (a chunk of a file).
pub const DATA_MAX: usize = 16 << 20;
/// How long one frame may take to arrive, by default.
pub const FRAME_TIME: Duration = Duration::from_secs(30);

pub struct Channel<S> {
    io: S,
    noise: snow::TransportState,
    remote: [u8; 32],
    hash: Vec<u8>,
    frame_time: Duration,
}

fn noise_err(e: snow::Error) -> PeerError {
    PeerError::Protocol(format!("encryption: {e}"))
}

/// Read exactly `buf.len()` bytes before `deadline`.
fn read_by(io: &mut impl Read, buf: &mut [u8], deadline: Instant) -> Result<()> {
    let mut n = 0;
    while n < buf.len() {
        if Instant::now() > deadline {
            return Err(PeerError::Timeout);
        }
        match io.read(&mut buf[n..]) {
            Ok(0) => return Err(PeerError::Io("the other computer closed the connection".into())),
            Ok(k) => n += k,
            // (a socket's own read timeout only wakes the loop to look at the deadline)
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn read_frame(io: &mut impl Read, within: Duration) -> Result<Vec<u8>> {
    let deadline = Instant::now() + within;
    let mut len = [0u8; 2];
    read_by(io, &mut len, deadline)?;
    let mut msg = vec![0u8; usize::from(u16::from_be_bytes(len))];
    read_by(io, &mut msg, deadline)?;
    Ok(msg)
}

fn write_frame(io: &mut impl Write, msg: &[u8]) -> Result<()> {
    let len = u16::try_from(msg.len()).map_err(|_| PeerError::TooLarge)?;
    io.write_all(&len.to_be_bytes())?;
    io.write_all(msg)?;
    Ok(())
}

impl<S: Read + Write> Channel<S> {
    /// Start a conversation (this side speaks first).
    pub fn initiate(io: S, key: &DeviceKey) -> Result<Channel<S>> {
        Self::handshake(io, key, true)
    }

    /// Answer a conversation the other side started.
    pub fn respond(io: S, key: &DeviceKey) -> Result<Channel<S>> {
        Self::handshake(io, key, false)
    }

    fn handshake(mut io: S, key: &DeviceKey, initiator: bool) -> Result<Channel<S>> {
        let params = NOISE.parse().map_err(|e| PeerError::Protocol(format!("{e:?}")))?;
        let builder = snow::Builder::new(params).local_private_key(key.private()).and_then(|b| b.prologue(PROLOGUE)).map_err(noise_err)?;
        let mut hs = if initiator { builder.build_initiator() } else { builder.build_responder() }.map_err(noise_err)?;
        let mut buf = vec![0u8; MAX_FRAME];
        while !hs.is_handshake_finished() {
            if hs.is_my_turn() {
                let n = hs.write_message(&[], &mut buf).map_err(noise_err)?;
                write_frame(&mut io, &buf[..n])?;
                io.flush()?;
            } else {
                let msg = read_frame(&mut io, FRAME_TIME)?;
                hs.read_message(&msg, &mut buf).map_err(|_| {
                    PeerError::Protocol(
                        "the handshake failed: the other computer runs another protocol version, or someone changed the conversation".into(),
                    )
                })?;
            }
        }
        let remote: [u8; 32] =
            hs.get_remote_static().and_then(|k| k.try_into().ok()).ok_or_else(|| PeerError::Protocol("no key from the other computer".into()))?;
        let hash = hs.get_handshake_hash().to_vec();
        let noise = hs.into_transport_mode().map_err(noise_err)?;
        Ok(Channel { io, noise, remote, hash, frame_time: FRAME_TIME })
    }

    /// The other computer's public key, proven by the handshake.
    pub fn remote_key(&self) -> &[u8; 32] {
        &self.remote
    }

    /// The handshake's hash: what both sides agree on, and nobody else can make them agree on.
    pub fn handshake_hash(&self) -> &[u8] {
        &self.hash
    }

    /// How long each frame may take to arrive from now on.
    pub fn set_frame_time(&mut self, t: Duration) {
        self.frame_time = t;
    }

    /// Send one message.
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        let total = u32::try_from(data.len()).map_err(|_| PeerError::TooLarge)?;
        let mut plain = Vec::with_capacity(CHUNK);
        let mut cipher = vec![0u8; MAX_FRAME];
        let mut rest = data;
        let mut first = true;
        loop {
            plain.clear();
            if first {
                plain.extend_from_slice(&total.to_be_bytes());
            }
            let take = (CHUNK - plain.len()).min(rest.len());
            plain.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            let n = self.noise.write_message(&plain, &mut cipher).map_err(noise_err)?;
            write_frame(&mut self.io, &cipher[..n])?;
            first = false;
            if rest.is_empty() {
                break;
            }
        }
        self.io.flush()?;
        Ok(())
    }

    /// Receive one message of at most `max` bytes.
    pub fn recv(&mut self, max: usize) -> Result<Vec<u8>> {
        let within = self.frame_time;
        self.recv_within(max, within)
    }

    /// [`Self::recv`] allowing `within` for each frame (waiting on a person, say).
    pub fn recv_within(&mut self, max: usize, within: Duration) -> Result<Vec<u8>> {
        let mut plain = vec![0u8; MAX_FRAME];
        let frame = read_frame(&mut self.io, within)?;
        let n = self.noise.read_message(&frame, &mut plain).map_err(|_| PeerError::Protocol("a message was changed on the way".into()))?;
        let first = plain.get(..n).ok_or_else(|| PeerError::Protocol("empty frame".into()))?;
        let total_bytes: [u8; 4] = first.get(..4).and_then(|b| b.try_into().ok()).ok_or_else(|| PeerError::Protocol("short frame".into()))?;
        let total = u32::from_be_bytes(total_bytes) as usize;
        if total > max {
            return Err(PeerError::TooLarge);
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&first[4..]);
        while out.len() < total {
            let frame = read_frame(&mut self.io, self.frame_time)?;
            let n = self.noise.read_message(&frame, &mut plain).map_err(|_| PeerError::Protocol("a message was changed on the way".into()))?;
            out.extend_from_slice(&plain[..n]);
        }
        if out.len() != total {
            return Err(PeerError::Protocol("a message longer than it said".into()));
        }
        Ok(out)
    }

    pub fn send_json<T: Serialize>(&mut self, v: &T) -> Result<()> {
        let text = serde_json::to_vec(v).map_err(|e| PeerError::Protocol(e.to_string()))?;
        self.send(&text)
    }

    pub fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T> {
        let bytes = self.recv(CONTROL_MAX)?;
        serde_json::from_slice(&bytes).map_err(|e| PeerError::Protocol(format!("unreadable message: {e}")))
    }

    pub fn recv_json_within<T: DeserializeOwned>(&mut self, within: Duration) -> Result<T> {
        let bytes = self.recv_within(CONTROL_MAX, within)?;
        serde_json::from_slice(&bytes).map_err(|e| PeerError::Protocol(format!("unreadable message: {e}")))
    }

    /// The stream underneath (to close it).
    pub fn into_inner(self) -> S {
        self.io
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    /// Two connected TCP streams on this computer.
    pub(crate) fn pair_of_streams() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        (a, b)
    }

    /// A conversation between two new keys: (initiator, responder, initiator key, responder key).
    pub(crate) fn talk() -> (Channel<TcpStream>, Channel<TcpStream>, DeviceKey, DeviceKey) {
        let (a, b) = pair_of_streams();
        let (ka, kb) = (DeviceKey::generate().unwrap(), DeviceKey::generate().unwrap());
        let kb_pub = *kb.public();
        let t = std::thread::spawn(move || (Channel::respond(b, &kb).unwrap(), kb));
        let ca = Channel::initiate(a, &ka).unwrap();
        let (cb, kb) = t.join().unwrap();
        assert_eq!(ca.remote_key(), &kb_pub);
        (ca, cb, ka, kb)
    }

    #[test]
    fn each_side_learns_the_others_key_and_they_agree_on_the_hash() {
        let (ca, cb, ka, kb) = talk();
        assert_eq!(ca.remote_key(), kb.public());
        assert_eq!(cb.remote_key(), ka.public());
        assert_eq!(ca.handshake_hash(), cb.handshake_hash());
    }

    #[test]
    fn messages_of_any_length_arrive_whole() {
        let (mut ca, mut cb, _, _) = talk();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let t = std::thread::spawn(move || {
            let small = cb.recv(10).unwrap();
            let got = cb.recv(DATA_MAX).unwrap();
            let empty = cb.recv(10).unwrap();
            (small, got, empty)
        });
        ca.send(b"hello").unwrap();
        ca.send(&big).unwrap();
        ca.send(&[]).unwrap();
        let (small, got, empty) = t.join().unwrap();
        assert_eq!(small, b"hello");
        assert_eq!(got, big);
        assert!(empty.is_empty());
    }

    #[test]
    fn a_message_larger_than_allowed_is_refused() {
        let (mut ca, mut cb, _, _) = talk();
        ca.send(&vec![7u8; 5_000]).unwrap();
        assert_eq!(cb.recv(4_000), Err(PeerError::TooLarge));
    }

    #[test]
    fn another_protocol_version_fails_the_handshake() {
        let (a, mut b) = pair_of_streams();
        let k = DeviceKey::generate().unwrap();
        // the other side answers with a handshake under another prologue
        let t = std::thread::spawn(move || {
            let other = DeviceKey::generate().unwrap();
            let params = NOISE.parse().unwrap();
            let mut hs = snow::Builder::new(params)
                .local_private_key(other.private())
                .unwrap()
                .prologue(b"lightcraft-sync/0")
                .unwrap()
                .build_responder()
                .unwrap();
            let mut buf = vec![0u8; MAX_FRAME];
            let m1 = read_frame(&mut b, FRAME_TIME).unwrap();
            hs.read_message(&m1, &mut buf).unwrap();
            let n = hs.write_message(&[], &mut buf).unwrap();
            write_frame(&mut b, &buf[..n]).unwrap();
        });
        assert!(matches!(Channel::initiate(a, &k), Err(PeerError::Protocol(_))));
        t.join().unwrap();
    }

    #[test]
    fn hostile_frames_end_the_conversation_without_a_panic() {
        // after a proper handshake, the other side sends garbage, a cut frame, then closes
        for garbage in [vec![0u8, 0], vec![0xff, 0xff, 1, 2, 3], vec![0, 40, 9, 9, 9], Vec::new()] {
            let (a, b) = pair_of_streams();
            let (ka, kb) = (DeviceKey::generate().unwrap(), DeviceKey::generate().unwrap());
            let t = std::thread::spawn(move || {
                let ch = Channel::respond(b, &kb).unwrap();
                let mut s = ch.into_inner();
                s.write_all(&garbage).unwrap();
            });
            let mut ca = Channel::initiate(a, &ka).unwrap();
            ca.set_frame_time(Duration::from_secs(5));
            t.join().unwrap();
            assert!(ca.recv(CONTROL_MAX).is_err());
        }
    }
}
