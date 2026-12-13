//! Local-network sync in the session: pairing with another computer, and syncing a library with it directly,
//! with no server (docs/library-sync.md). The transport is [`lightcraft_peer`]; what travels is what changes
//! files carry ([`crate::library_sync`]), then the photos' smart previews or files, as each computer chose.
//!
//! Network work runs on threads of its own: listening, pairing, and every conversation. They never touch
//! the session: what needs it (exporting and importing changes, finding and placing files) is asked of it
//! through events, which [`Session::poll_peers`] answers on the session's thread — the desktop calls it every
//! frame, `peer.sync` and `peer.listen` while they wait. Nothing listens or announces until a pairing window
//! is opened (`peer.visible`) or a paired computer syncs automatically.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_catalog::sync::Kind;
use lightcraft_catalog::{Op, PhotoId, Source};
use lightcraft_peer::channel::Channel;
use lightcraft_peer::discovery::{Discovery, Nearby, parse_address};
use lightcraft_peer::identity::{DeviceKey, fingerprint};
use lightcraft_peer::keystore::KeyStore;
use lightcraft_peer::peers::{Content, PeerList, PeerRecord};
use lightcraft_peer::{PeerError, hex, pairing, transfer, unhex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::{EngineError, Result, Session};

/// The version of what two LightCraft computers say to each other once the channel is open.
const PROTO: u32 = 1;
/// How long a pairing window stays open.
pub const PAIR_WINDOW_MS: u64 = 120_000;
/// Conversations served at once (more wait for a free one; a connection that stalls its handshake holds
/// one only for the handshake's deadline).
const MAX_SERVED: usize = 8;
/// How long a conversation waits for the session to answer it.
const HOST_TIME: Duration = Duration::from_secs(600);
/// A socket's read timeout: how often a waiting read looks at its deadline.
const READ_TICK: Duration = Duration::from_millis(500);
/// Automatic sync looks for its computers this often (for their changes, or after a failed sync)…
const AUTO_EVERY_MS: u64 = 30_000;
/// …and syncs this library's changes once they have been still this long…
const AUTO_QUIET_MS: u64 = 3_000;
/// …but not twice within this long.
const AUTO_GAP_MS: u64 = 2_000;
/// Free space kept on a drive that takes photos' files.
const SPARE_BYTES: u64 = 512 << 20;
/// The largest changes file a conversation takes.
const MAX_CHANGES: u64 = 8 << 30;
/// Files asked for in one message (each about 70 bytes of JSON: well under a control message's limit).
const WANTS_PER_MESSAGE: usize = 400;
/// Finished syncs remembered for `peer.info`.
const REPORTS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Pair,
    Sync,
}

/// What two computers say once the channel is open.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
enum Msg {
    Hello {
        proto: u32,
        name: String,
        mode: Mode,
        #[serde(default)]
        library: Option<String>,
    },
    Refuse {
        why: String,
    },
    /// A changes file follows (sent with [`transfer::send_file`]).
    Changes {
        bytes: u64,
    },
    /// The files a computer asks for.
    Need {
        items: Vec<Want>,
    },
    /// What the other can send of them, item for item (`size` 0: not here).
    Have {
        items: Vec<u64>,
    },
    /// The items (by place in the `Need`) the asking computer takes: they follow in that order.
    Take {
        items: Vec<usize>,
    },
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FileKind {
    Preview,
    Original,
}

/// A file a computer asks for: a photo's smart preview or original, by its global id, from `offset` (what
/// a cut transfer left).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Want {
    gid: String,
    kind: FileKind,
    #[serde(default)]
    offset: u64,
}

/// What a conversation asks of the session.
pub(crate) enum HostCall {
    /// This library's replica and name.
    Hello,
    Export {
        for_library: Option<String>,
        path: PathBuf,
    },
    Import {
        path: PathBuf,
    },
    /// The files to ask the computer with key `peer` for, each with the partial file to receive it into.
    Needs {
        peer: String,
    },
    /// Where the files asked for are here, and their size.
    Resolve {
        wants: Vec<Want>,
    },
    /// Whether `bytes` more fit on the drive.
    Room {
        bytes: u64,
    },
    /// A file asked for arrived whole in `part`.
    Received {
        want: Want,
        part: PathBuf,
    },
}

pub(crate) enum HostReply {
    Hello { replica: String },
    Done(Value),
    Needs(Vec<(Want, PathBuf)>),
    Resolved(Vec<Option<(PathBuf, u64)>>),
    Room(bool),
}

enum Event {
    Host {
        call: HostCall,
        reply: Sender<std::result::Result<HostReply, String>>,
    },
    PairCode {
        id: u64,
        name: String,
        key: String,
        code: String,
        decide: Sender<bool>,
    },
    Paired {
        id: u64,
        record: PeerRecord,
    },
    PairFailed {
        id: u64,
        why: String,
    },
    /// A sync ended; `served`: another computer started it.
    Finished {
        conv: u64,
        key: String,
        address: Option<String>,
        served: bool,
        report: std::result::Result<Value, String>,
    },
}

/// Called from the network threads when they hand the session something: the window that answers them
/// then draws a frame at once rather than at its next tick.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// What the network threads share.
struct Shared {
    key: DeviceKey,
    list: Mutex<PeerList>,
    /// Until when (wall-clock ms) pairing requests are taken.
    visible_until: AtomicU64,
    events: Sender<Event>,
    wake: Arc<Mutex<Option<Waker>>>,
    serving: AtomicUsize,
    next: AtomicU64,
}

impl Shared {
    /// Hand the session an event, and wake whoever answers it.
    fn send(&self, e: Event) -> std::result::Result<(), PeerError> {
        let r = self.events.send(e).map_err(|_| PeerError::Io("LightCraft closed the library".into()));
        if let Ok(w) = self.wake.lock()
            && let Some(w) = w.as_ref()
        {
            w();
        }
        r
    }

    fn visible(&self) -> bool {
        self.visible_until.load(Ordering::Relaxed) > crate::library_sync::system_ms()
    }

    /// Take pairing requests for `ms` from now (0: no longer).
    fn open_for(&self, ms: u64) {
        let until = if ms == 0 { 0 } else { crate::library_sync::system_ms().saturating_add(ms) };
        self.visible_until.store(until, Ordering::Relaxed);
    }

    fn name(&self) -> String {
        self.list.lock().map(|l| l.name().to_string()).unwrap_or_default()
    }

    fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed).saturating_add(1)
    }
}

/// A pairing waiting for its owner's answer (or done).
struct Pending {
    name: String,
    key: String,
    code: String,
    decide: Option<Sender<bool>>,
    outcome: Option<std::result::Result<(), String>>,
}

/// The session's side of local-network sync.
pub struct Service {
    keys: Option<Arc<dyn KeyStore>>,
    list_path: Option<PathBuf>,
    bind: String,
    shared: Option<Arc<Shared>>,
    events: Option<Receiver<Event>>,
    listening: Option<(Arc<AtomicBool>, u16)>,
    discovery: Option<Discovery>,
    nearby: Vec<Nearby>,
    pending: BTreeMap<u64, Pending>,
    running: BTreeMap<u64, (String, TaskGuard)>,
    reports: Vec<Value>,
    /// Originals asked for with `photo.downloadOriginal`, fetched by the next sync that has them.
    wanted: BTreeSet<PhotoId>,
    failures: u32,
    backoff_until: u64,
    last_auto: u64,
    /// Why pairings failed before a code was shown (a refusal, no answer), newest last.
    pair_errors: Vec<String>,
    wake: Arc<Mutex<Option<Waker>>>,
    /// The last sync this computer started failed: automatic sync waits [`AUTO_EVERY_MS`] to try again.
    auto_failed: bool,
    /// Whether launch looked for computers synced automatically (then network sync starts on its own).
    launch_checked: bool,
}

impl Default for Service {
    fn default() -> Self {
        Service {
            keys: None,
            list_path: None,
            bind: "0.0.0.0:0".into(),
            shared: None,
            events: None,
            listening: None,
            discovery: None,
            nearby: Vec::new(),
            pending: BTreeMap::new(),
            running: BTreeMap::new(),
            reports: Vec::new(),
            wanted: BTreeSet::new(),
            failures: 0,
            backoff_until: 0,
            last_auto: 0,
            pair_errors: Vec::new(),
            wake: Arc::new(Mutex::new(None)),
            auto_failed: false,
            launch_checked: false,
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some((stop, _)) = &self.listening {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(d) = self.discovery.take() {
            d.stop();
        }
    }
}

impl Service {
    /// Whom the network threads wake when they hand the session something (the desktop: its window).
    pub fn set_waker(&mut self, w: Waker) {
        if let Ok(mut at) = self.wake.lock() {
            *at = Some(w);
        }
    }

    pub fn has_waker(&self) -> bool {
        self.wake.lock().is_ok_and(|w| w.is_some())
    }
}

fn peer_err(e: PeerError) -> EngineError {
    EngineError::Other(e.to_string())
}

/// The session's answers, asked from a conversation's thread.
struct Proxy {
    sh: Arc<Shared>,
}

impl Proxy {
    fn call(&self, call: HostCall) -> lightcraft_peer::Result<HostReply> {
        let (tx, rx) = channel();
        self.sh.send(Event::Host { call, reply: tx })?;
        rx.recv_timeout(HOST_TIME).map_err(|_| PeerError::Timeout)?.map_err(PeerError::Io)
    }
}

fn tcp(stream: &TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_TICK));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_nodelay(true);
}

fn connect(addrs: &[SocketAddr]) -> lightcraft_peer::Result<TcpStream> {
    let mut last = PeerError::Io("no address to reach it at".into());
    for a in addrs {
        match TcpStream::connect_timeout(a, Duration::from_secs(5)) {
            Ok(s) => {
                tcp(&s);
                return Ok(s);
            }
            Err(e) => {
                use std::io::ErrorKind as K;
                last = match e.kind() {
                    K::ConnectionRefused | K::TimedOut | K::HostUnreachable | K::NetworkUnreachable | K::AddrNotAvailable => PeerError::Unreachable,
                    _ => e.into(),
                };
            }
        }
    }
    Err(last)
}

fn expect<T>(m: Msg, take: impl FnOnce(Msg) -> Option<T>) -> lightcraft_peer::Result<T> {
    if let Msg::Refuse { why } = &m {
        return Err(PeerError::Protocol(why.clone()));
    }
    take(m).ok_or_else(|| PeerError::Protocol("out of turn".into()))
}

/// Ask for one batch of files and receive those the other computer has (and that fit here).
fn take_files<S: Read + Write>(ch: &mut Channel<S>, host: &Proxy, needs: &[(Want, PathBuf)], report: &mut Value) -> lightcraft_peer::Result<u64> {
    ch.send_json(&Msg::Need { items: needs.iter().map(|(w, _)| w.clone()).collect() })?;
    let have = expect(ch.recv_json()?, |m| match m {
        Msg::Have { items } => Some(items),
        _ => None,
    })?;
    let mut take = Vec::new();
    let mut bytes = 0u64;
    for (i, size) in have.iter().enumerate().take(needs.len()) {
        if *size > 0 {
            take.push(i);
            bytes = bytes.saturating_add(size.saturating_sub(needs[i].0.offset));
        }
    }
    if !take.is_empty() && !matches!(host.call(HostCall::Room { bytes })?, HostReply::Room(true)) {
        report["notEnoughSpace"] = json!(bytes);
        take.clear();
    }
    ch.send_json(&Msg::Take { items: take.clone() })?;
    let mut got = 0;
    for i in take {
        let (want, part) = &needs[i];
        if let Some(dir) = part.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if transfer::recv_file(ch, part, have[i])? {
            host.call(HostCall::Received { want: want.clone(), part: part.clone() })?;
            got += 1;
        }
    }
    Ok(got)
}

/// Answer one batch of files asked for: say which are here, then send those taken.
fn give_files<S: Read + Write>(ch: &mut Channel<S>, host: &Proxy, wants: &[Want]) -> lightcraft_peer::Result<()> {
    if wants.len() > WANTS_PER_MESSAGE {
        return Err(PeerError::TooLarge);
    }
    let HostReply::Resolved(found) = host.call(HostCall::Resolve { wants: wants.to_vec() })? else {
        return Err(PeerError::Protocol("resolve".into()));
    };
    ch.send_json(&Msg::Have { items: found.iter().map(|f| f.as_ref().map_or(0, |(_, size)| *size)).collect() })?;
    let take = expect(ch.recv_json()?, |m| match m {
        Msg::Take { items } => Some(items),
        _ => None,
    })?;
    for i in take {
        let Some((path, _)) = found.get(i).and_then(Option::as_ref) else {
            return Err(PeerError::Protocol("asked for a file not offered".into()));
        };
        transfer::send_file(ch, path, wants.get(i).map_or(0, |w| w.offset))?;
    }
    Ok(())
}

/// Milliseconds, for reports.
fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The conversation of one sync, on either side: the changes each way (the side that started first), then
/// the files each side asks for.
fn converse<S: Read + Write>(
    ch: &mut Channel<S>,
    host: &Proxy,
    starter: bool,
    their_library: Option<String>,
    key: &str,
    tmp: &Path,
) -> lightcraft_peer::Result<Value> {
    let mut report = json!({});
    let started = std::time::Instant::now();
    for turn in 0..2 {
        if (turn == 0) == starter {
            let path = tmp.join(format!("out-{turn}.lcchanges"));
            host.call(HostCall::Export { for_library: their_library.clone(), path: path.clone() })?;
            let bytes = std::fs::metadata(&path)?.len();
            ch.send_json(&Msg::Changes { bytes })?;
            transfer::send_file(ch, &path, 0)?;
            report["sentBytes"] = json!(bytes);
        } else {
            let bytes = expect(ch.recv_json()?, |m| match m {
                Msg::Changes { bytes } => Some(bytes),
                _ => None,
            })?;
            if bytes > MAX_CHANGES {
                return Err(PeerError::TooLarge);
            }
            if !matches!(host.call(HostCall::Room { bytes })?, HostReply::Room(true)) {
                return Err(PeerError::Io(format!("no room for {bytes} bytes of changes on this computer's drive")));
            }
            let part = tmp.join(format!("in-{turn}.lcchanges"));
            if !transfer::recv_file(ch, &part, bytes)? {
                return Err(PeerError::Protocol("the changes file was damaged on the way".into()));
            }
            if let HostReply::Done(v) = host.call(HostCall::Import { path: part })? {
                report["received"] = v;
            }
        }
    }
    let changes_ms = ms(started.elapsed());
    let mut files = 0u64;
    for turn in 0..2 {
        if (turn == 0) == starter {
            let HostReply::Needs(needs) = host.call(HostCall::Needs { peer: key.to_string() })? else {
                return Err(PeerError::Protocol("needs".into()));
            };
            // in batches, each under a control message's size; an empty one ends the asking
            for batch in needs.chunks(WANTS_PER_MESSAGE) {
                files += take_files(ch, host, batch, &mut report)?;
            }
            ch.send_json(&Msg::Need { items: Vec::new() })?;
        } else {
            loop {
                let wants = expect(ch.recv_json()?, |m| match m {
                    Msg::Need { items } => Some(items),
                    _ => None,
                })?;
                if wants.is_empty() {
                    break;
                }
                give_files(ch, host, &wants)?;
            }
        }
    }
    report["files"] = json!(files);
    // how long each part took
    report["ms"] = json!({"changes": changes_ms, "files": ms(started.elapsed()).saturating_sub(changes_ms)});
    ch.send_json(&Msg::Done)?;
    expect(ch.recv_json()?, |m| matches!(m, Msg::Done).then_some(()))?;
    Ok(report)
}

/// Pair over an open channel, on either side.
fn pair<S: Read + Write>(
    ch: &mut Channel<S>,
    sh: &Shared,
    starter: bool,
    name: String,
    address: Option<String>,
) -> lightcraft_peer::Result<(u64, PeerRecord)> {
    let code = if starter { pairing::as_initiator(ch)? } else { pairing::as_responder(ch)? };
    let key = hex(ch.remote_key());
    let id = sh.next();
    let (tx, rx) = channel();
    sh.send(Event::PairCode { id, name: name.clone(), key: key.clone(), code: code.to_string(), decide: tx }).map_err(|_| PeerError::Refused)?;
    let accept = rx.recv_timeout(pairing::CONFIRM_TIME).unwrap_or(false);
    match pairing::confirm(ch, accept) {
        Ok(()) => {
            let record = PeerRecord {
                key,
                name,
                paired: String::new(),
                forgotten: false,
                content: Content::default(),
                auto: false,
                destination: None,
                address,
                last_sync: None,
            };
            Ok((id, record))
        }
        Err(e) => {
            let _ = sh.send(Event::PairFailed { id, why: e.to_string() });
            Err(e)
        }
    }
}

/// A folder of its own for one conversation's changes files (two sessions of one process, as in tests, each
/// have their own, whatever their conversations' numbers).
fn temp_dir(conv: u64) -> lightcraft_peer::Result<PathBuf> {
    let unique = lightcraft_catalog::sync::state::new_id(crate::library_sync::system_ms());
    let d = std::env::temp_dir().join(format!("lightcraft-sync-{}-{conv}-{unique}", std::process::id()));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Serve one conversation another computer started.
fn serve(stream: TcpStream, sh: Arc<Shared>) {
    tcp(&stream);
    let address = stream.peer_addr().ok().map(|a| a.to_string());
    let conv = sh.next();
    let result = (|| -> lightcraft_peer::Result<Option<(String, Value)>> {
        let mut ch = Channel::respond(stream, &sh.key)?;
        let key = hex(ch.remote_key());
        let (proto, name, mode, library) = expect(ch.recv_json()?, |m| match m {
            Msg::Hello { proto, name, mode, library } => Some((proto, name, mode, library)),
            _ => None,
        })?;
        let refuse = |ch: &mut Channel<TcpStream>, why: &str| {
            let _ = ch.send_json(&Msg::Refuse { why: why.into() });
        };
        if proto != PROTO {
            refuse(&mut ch, "another version of LightCraft sync: update both computers");
            return Err(PeerError::Version);
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        let (pinned, forgotten) = match sh.list.lock() {
            Ok(l) => (l.pinned(&key).cloned(), l.get(&key).is_some_and(|p| p.forgotten)),
            Err(_) => (None, false),
        };
        match mode {
            Mode::Pair => {
                if !sh.visible() {
                    refuse(&mut ch, "this computer isn't open for pairing (Settings → Other Computers → Pair a Computer…)");
                    return Err(PeerError::Refused);
                }
                ch.send_json(&Msg::Hello { proto: PROTO, name: sh.name(), mode: Mode::Pair, library: None })?;
                // (no address kept: the one it came from is its outgoing port)
                let (id, record) = pair(&mut ch, &sh, false, name, None)?;
                let _ = sh.send(Event::Paired { id, record });
                Ok(None)
            }
            Mode::Sync => {
                let Some(_record) = pinned else {
                    refuse(
                        &mut ch,
                        if forgotten { "this computer forgot yours: pair them again" } else { "your computer isn't paired with this one" },
                    );
                    return Err(if forgotten { PeerError::Forgotten } else { PeerError::UnknownPeer });
                };
                let host = Proxy { sh: sh.clone() };
                let HostReply::Hello { replica } = host.call(HostCall::Hello)? else { return Err(PeerError::Protocol("hello".into())) };
                ch.send_json(&Msg::Hello { proto: PROTO, name: sh.name(), mode: Mode::Sync, library: Some(replica) })?;
                let tmp = temp_dir(conv)?;
                let r = converse(&mut ch, &host, false, library, &key, &tmp);
                let _ = std::fs::remove_dir_all(&tmp);
                Ok(Some((key, r?)))
            }
        }
    })();
    sh.serving.fetch_sub(1, Ordering::Relaxed);
    match result {
        Ok(Some((key, report))) => {
            // (the address it came from is its own outgoing port: nothing to reach it at later)
            let _ = sh.send(Event::Finished { conv, key, address: None, served: true, report: Ok(report) });
        }
        Ok(None) => {}
        Err(e) => log::info!("sync: a conversation from {} ended: {e}", address.as_deref().unwrap_or("?")),
    }
}

/// Listen on `bind`; when it leaves the port to the system, on the port listened on last if it is free.
fn listen(sh: Arc<Shared>, bind: &str) -> std::io::Result<(Arc<AtomicBool>, u16)> {
    let last = sh.list.lock().ok().and_then(|l| l.port);
    let again = match (bind.strip_suffix(":0"), last) {
        (Some(host), Some(port)) => TcpListener::bind(format!("{host}:{port}")).ok(),
        _ => None,
    };
    let listener = match again {
        Some(l) => l,
        None => TcpListener::bind(bind)?,
    };
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::Builder::new().name("lightcraft-sync-listen".into()).spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if sh.serving.fetch_add(1, Ordering::Relaxed) >= MAX_SERVED {
                        sh.serving.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let sh = sh.clone();
                    if std::thread::Builder::new().name("lightcraft-sync-serve".into()).spawn(move || serve(stream, sh)).is_err() {
                        log::warn!("sync: can't start a thread for a conversation");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => {
                    log::warn!("sync: listening: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
    })?;
    Ok((stop, port))
}

/// A stable hash of a settings folder's path (FNV-1a), naming its key in the credential store.
fn folder_hash(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What the top bar's icon shows of network sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerBadge {
    /// A sync runs.
    pub syncing: bool,
    /// A pairing waits for this computer's owner to compare its code.
    pub asking: bool,
    /// Changes made here that no computer synced with has yet.
    pub unsynced: bool,
}

/// This computer's address on the network it would reach others through, found by asking the system which
/// interface a packet to a documentation address (RFC 5737) would leave by: a UDP "connect" sends nothing.
fn local_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// A path component made safe: no separators, no `..`, no control characters, no name Windows keeps.
fn safe_component(s: &str) -> String {
    let mut out: String =
        s.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    out = out.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    let stem = out.split('.').next().unwrap_or_default().to_ascii_uppercase();
    if out.is_empty() || ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "LPT1", "LPT2", "LPT3"].contains(&stem.as_str()) {
        out = format!("_{out}");
    }
    out.chars().take(120).collect()
}

/// A free path like `path` (`name (2).ext`, … when it is taken).
fn free_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..10_000).map(|n| path.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap_or_else(|| path.to_path_buf())
}

impl Service {
    /// Use `keys` for this computer's key and `list` for the paired computers; listen on `bind`.
    pub fn configure(&mut self, keys: Arc<dyn KeyStore>, list: PathBuf, bind: &str) {
        self.keys = Some(keys);
        self.list_path = Some(list);
        self.bind = bind.into();
    }

    fn save_list(&self) -> Result<()> {
        let (Some(sh), Some(path)) = (&self.shared, &self.list_path) else { return Ok(()) };
        let text = sh.list.lock().map(|l| l.to_json()).unwrap_or_default();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("{}: {e}", dir.display())))?;
        }
        lightcraft_catalog::safe_file::write_atomic(path, text.as_bytes()).map_err(|e| EngineError::Other(format!("{}: {e}", path.display())))
    }

    fn list(&self) -> PeerList {
        self.shared.as_ref().and_then(|s| s.list.lock().ok().map(|l| l.clone())).unwrap_or_default()
    }

    fn edit_list(&self, f: impl FnOnce(&mut PeerList)) -> Result<()> {
        if let Some(sh) = &self.shared
            && let Ok(mut l) = sh.list.lock()
        {
            f(&mut l);
        }
        self.save_list()
    }
}

impl Session {
    /// Keep this computer's sync key in the system's credential store and the paired computers in the
    /// settings folder (`peers.json`). Hosts with a network select it; without it a session doesn't sync
    /// over the network (tests choose their own).
    pub fn with_default_peers(mut self) -> Self {
        if let Some(dir) = crate::config::config_dir() {
            // one key per settings folder: two installations on one computer (Stable and Nightly, a portable
            // copy) are two computers to each other, never one identity shared
            let account = format!("device-{:016x}", folder_hash(&dir.to_string_lossy()));
            self.peers.configure(Arc::new(lightcraft_peer::keystore::SystemKeyStore::new(&account)), dir.join("peers.json"), "0.0.0.0:0");
        }
        self
    }

    /// Network sync's shared state, loaded the first time it is needed.
    fn peer_shared(&mut self) -> Result<Arc<Shared>> {
        if let Some(sh) = &self.peers.shared {
            return Ok(sh.clone());
        }
        let keys =
            self.peers.keys.clone().ok_or_else(|| EngineError::Other("this LightCraft doesn't sync over the network (no key store)".into()))?;
        let key = DeviceKey::load_or_create(keys.as_ref()).map_err(peer_err)?;
        let list = match &self.peers.list_path {
            Some(p) => match std::fs::read_to_string(p) {
                Ok(text) => PeerList::from_json(&text).map_err(EngineError::Other)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => PeerList::default(),
                Err(e) => return Err(EngineError::Other(format!("{}: {e}", p.display()))),
            },
            None => PeerList::default(),
        };
        let (tx, rx) = channel();
        let sh = Arc::new(Shared {
            key,
            list: Mutex::new(list),
            visible_until: AtomicU64::new(0),
            events: tx,
            wake: self.peers.wake.clone(),
            serving: AtomicUsize::new(0),
            next: AtomicU64::new(0),
        });
        self.peers.shared = Some(sh.clone());
        self.peers.events = Some(rx);
        Ok(sh)
    }

    /// Answer the network threads: pairing codes to show, what conversations ask of the library, syncs
    /// that ended; and open or close listening as pairing windows and automatic sync need. Cheap when
    /// nothing happened.
    pub fn poll_peers(&mut self) {
        // a computer synced automatically: listen for it from launch, not once the panel was first opened
        if !self.peers.launch_checked && self.peers.shared.is_none() {
            self.peers.launch_checked = true;
            let auto = self
                .peers
                .list_path
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|t| PeerList::from_json(&t).ok())
                .is_some_and(|l| l.paired().any(|p| p.auto));
            if auto && let Err(e) = self.peer_shared() {
                log::warn!("sync: automatic sync can't start: {e}");
            }
        }
        let events: Vec<Event> = match &self.peers.events {
            Some(rx) => rx.try_iter().collect(),
            None => return,
        };
        for e in events {
            match e {
                Event::Host { call, reply } => {
                    let r = self.host_call(call);
                    let _ = reply.send(r);
                }
                Event::PairCode { id, name, key, code, decide } => {
                    self.peers.pending.insert(id, Pending { name, key, code, decide: Some(decide), outcome: None });
                }
                Event::Paired { id, mut record } => {
                    record.paired = (self.clock)();
                    let _ = self.peers.edit_list(|l| l.add(record));
                    self.peers.failures = 0;
                    if let Some(p) = self.peers.pending.get_mut(&id) {
                        p.outcome = Some(Ok(()));
                    }
                }
                Event::PairFailed { id, why } => {
                    self.peers.failures += 1;
                    if self.peers.failures >= 3 {
                        let wait = 60_000u64 << (self.peers.failures - 3).min(6);
                        self.peers.backoff_until = (self.sync_clock)().saturating_add(wait);
                    }
                    match self.peers.pending.get_mut(&id) {
                        Some(p) => {
                            p.outcome = Some(Err(why));
                            p.decide = None;
                        }
                        None => self.peers.pair_errors.push(why),
                    }
                }
                Event::Finished { conv, key, address, served, report } => {
                    self.peers.running.remove(&conv);
                    if !served {
                        self.peers.auto_failed = report.is_err();
                    }
                    let now = (self.clock)();
                    if report.is_ok() {
                        let _ = self.peers.edit_list(|l| {
                            if let Some(p) = l.get_mut(&key) {
                                p.last_sync = Some(now.clone());
                                if address.is_some() {
                                    p.address = address.clone();
                                }
                            }
                        });
                    }
                    let name = self.peers.list().get(&key).map(|p| p.name.clone()).unwrap_or_default();
                    let mut r = match report {
                        Ok(v) => json!({"ok": true, "report": v}),
                        Err(why) => json!({"ok": false, "error": why}),
                    };
                    r["conversation"] = json!(conv);
                    r["served"] = json!(served);
                    r["computer"] = json!(name);
                    r["at"] = json!(now);
                    self.peers.reports.push(r);
                    if self.peers.reports.len() > REPORTS {
                        self.peers.reports.remove(0);
                    }
                }
            }
        }
        self.peers_tick();
    }

    /// Open or close listening; start automatic syncs that are due.
    fn peers_tick(&mut self) {
        let Some(sh) = self.peers.shared.clone() else { return };
        let now = (self.sync_clock)();
        let auto: Vec<PeerRecord> = self.peers.list().paired().filter(|p| p.auto).cloned().collect();
        let want = sh.visible() || !auto.is_empty();
        if want && self.peers.listening.is_none() {
            match listen(sh.clone(), &self.peers.bind) {
                Ok((stop, port)) => {
                    self.peers.listening = Some((stop, port));
                    if self.peers.list().port != Some(port) {
                        let _ = self.peers.edit_list(|l| l.port = Some(port));
                    }
                    // (listening on this computer only, as tests do: nothing to announce to the network)
                    if !self.peers.bind.starts_with("127.") {
                        match Discovery::start(&sh.name(), port) {
                            Ok(d) => self.peers.discovery = Some(d),
                            Err(e) => log::warn!("sync: {e} (other computers can still use this one's address)"),
                        }
                    }
                }
                Err(e) => log::warn!("sync: can't listen on {}: {e}", self.peers.bind),
            }
        } else if !want && let Some((stop, _)) = self.peers.listening.take() {
            stop.store(true, Ordering::Relaxed);
            if let Some(d) = self.peers.discovery.take() {
                d.stop();
            }
        }
        if let Some(d) = self.peers.discovery.as_mut() {
            self.peers.nearby = d.nearby();
        }
        // automatic sync: this library's changes once they have been still a moment; otherwise now and then, for
        // the others' (they also sync theirs here as they make them). Not while another sync, an import or an
        // export runs, nor while edits are still coming.
        let state = self.library.as_ref().and_then(|l| l.sync.as_ref());
        let quiet = state.is_none_or(|s| now.saturating_sub(s.last_change_ms()) >= AUTO_QUIET_MS);
        let changed = state.is_some_and(lightcraft_catalog::sync::SyncState::unsynced);
        let since = now.saturating_sub(self.peers.last_auto);
        let due = if changed && !self.peers.auto_failed { since >= AUTO_GAP_MS } else { since >= AUTO_EVERY_MS };
        let busy = !self.peers.running.is_empty() || sh.serving.load(Ordering::Relaxed) > 0 || self.activity.list().iter().any(|t| t.kind != "sync");
        if auto.is_empty() || busy || !quiet || !due || self.library.is_none() {
            return;
        }
        self.peers.last_auto = now;
        for p in auto {
            if self.start_sync(&p.key, None).is_ok() {
                break;
            }
        }
    }

    /// Where computer `key` may be: the address given, the last one it was reached at, then every computer
    /// seen on the network (the handshake tells which is which).
    fn addresses(&self, key: &str, given: Option<&str>) -> Result<Vec<SocketAddr>> {
        if let Some(a) = given {
            return parse_address(a).map_err(peer_err);
        }
        let mut out = Vec::new();
        if let Some(a) = self.peers.list().get(key).and_then(|p| p.address.clone()) {
            out.extend(parse_address(&a).unwrap_or_default());
        }
        out.extend(self.peers.nearby.iter().flat_map(|n| n.addresses.iter().copied()));
        if out.is_empty() {
            return Err(EngineError::Other("that computer isn't on this network (or give its address)".into()));
        }
        Ok(out)
    }

    /// The paired computer `device` names: its key, fingerprint or name.
    fn peer_named(&mut self, device: &str) -> Result<PeerRecord> {
        self.peer_shared()?;
        let list = self.peers.list();
        let d = device.trim();
        let found: Vec<&PeerRecord> = list
            .paired()
            .filter(|p| {
                p.key.eq_ignore_ascii_case(d)
                    || unhex(&p.key).is_some_and(|k| fingerprint(&k).replace(' ', "").eq_ignore_ascii_case(&d.replace(' ', "")))
                    || p.name == d
            })
            .collect();
        match found.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(EngineError::Other(format!("no paired computer “{d}” (peer.info lists them)"))),
            _ => Err(EngineError::Other(format!("several paired computers are called “{d}”: give its fingerprint"))),
        }
    }

    /// Start syncing with paired computer `key` on a thread of its own; its row is in the activity stack.
    fn start_sync(&mut self, key: &str, address: Option<&str>) -> Result<u64> {
        if self.library.is_none() {
            return Err(EngineError::Other("open a library first".into()));
        }
        let sh = self.peer_shared()?;
        let record = self.peers.list().pinned(key).cloned().ok_or_else(|| EngineError::Other("that computer isn't paired with this one".into()))?;
        if self.peers.running.values().any(|(k, _)| *k == record.key) {
            return Err(EngineError::Other(format!("already syncing with {}", record.name)));
        }
        let addrs = self.addresses(&record.key, address)?;
        let conv = sh.next();
        let guard = self.activity.start("sync", &format!("Syncing with {}", record.name), Cancel::No);
        self.peers.running.insert(conv, (record.key.clone(), guard));
        let want = record.key.clone();
        std::thread::Builder::new()
            .name("lightcraft-sync".into())
            .spawn(move || {
                let mut reached = None;
                let begun = std::time::Instant::now();
                let report = (|| -> lightcraft_peer::Result<Value> {
                    let host = Proxy { sh: sh.clone() };
                    let HostReply::Hello { replica } = host.call(HostCall::Hello)? else { return Err(PeerError::Protocol("hello".into())) };
                    let mut last = PeerError::UnknownPeer;
                    for a in addrs {
                        let stream = match connect(&[a]) {
                            Ok(s) => s,
                            Err(e) => {
                                last = e;
                                continue;
                            }
                        };
                        let mut ch = match Channel::initiate(stream, &sh.key) {
                            Ok(c) => c,
                            Err(e) => {
                                last = e;
                                continue;
                            }
                        };
                        // another computer answered there: not the one asked for
                        if !hex(ch.remote_key()).eq_ignore_ascii_case(&want) {
                            continue;
                        }
                        reached = Some(a.to_string());
                        ch.send_json(&Msg::Hello { proto: PROTO, name: sh.name(), mode: Mode::Sync, library: Some(replica.clone()) })?;
                        let library = expect(ch.recv_json()?, |m| match m {
                            Msg::Hello { proto: PROTO, library, .. } => Some(library),
                            _ => None,
                        })?;
                        let connected = ms(begun.elapsed());
                        let tmp = temp_dir(conv)?;
                        let r = converse(&mut ch, &host, true, library, &want, &tmp);
                        let _ = std::fs::remove_dir_all(&tmp);
                        return r.map(|mut v| {
                            v["ms"]["connect"] = json!(connected);
                            v["ms"]["total"] = json!(ms(begun.elapsed()));
                            v
                        });
                    }
                    Err(last)
                })();
                let _ = sh.send(Event::Finished { conv, key: want, address: reached, served: false, report: report.map_err(|e| e.to_string()) });
            })
            .map_err(|e| EngineError::Other(format!("can't start syncing: {e}")))?;
        Ok(conv)
    }

    /// Wait (answering the network meanwhile) until conversation `conv` ends; its report.
    fn wait_for(&mut self, conv: u64, limit: Duration) -> Result<Value> {
        let start = std::time::Instant::now();
        loop {
            self.poll_peers();
            if !self.peers.running.contains_key(&conv)
                && let Some(r) = self.peers.reports.iter().rev().find(|r| r["conversation"] == json!(conv))
            {
                return Ok(r.clone());
            }
            if start.elapsed() > limit {
                return Err(EngineError::Other("the sync is taking long; it goes on in the background".into()));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    // ---- what conversations ask of the library

    fn host_call(&mut self, call: HostCall) -> std::result::Result<HostReply, String> {
        let e = |e: EngineError| e.to_string();
        match call {
            HostCall::Hello => {
                let now = (self.sync_clock)();
                let device = self.sync_device.clone();
                let lib = self.library.as_mut().ok_or("no library is open")?;
                let place = lib.dir.display().to_string();
                let catalog = &self.catalog;
                let s = lib.sync.get_or_insert_with(|| lightcraft_catalog::sync::SyncState::start(catalog, &device, &place, now));
                Ok(HostReply::Hello { replica: s.replica().to_string() })
            }
            HostCall::Export { for_library, path } => {
                let known = for_library.filter(|r| self.library.as_ref().and_then(|l| l.sync.as_ref()).is_some_and(|s| s.peers().contains_key(r)));
                // over the network, only what is shared
                self.export_changes(&path.to_string_lossy(), known.as_deref(), true).map(HostReply::Done).map_err(e)
            }
            HostCall::Import { path } => {
                let r = self.import_changes(&path.to_string_lossy(), false).map_err(e)?;
                let _ = self.persist();
                Ok(HostReply::Done(r))
            }
            HostCall::Needs { peer } => Ok(HostReply::Needs(self.needs(&peer))),
            HostCall::Resolve { wants } => {
                let scope = self.shared_scope();
                Ok(HostReply::Resolved(wants.iter().map(|w| self.resolve(w, scope.as_ref())).collect()))
            }
            HostCall::Room { bytes } => {
                let dir = self.library.as_ref().map(|l| l.dir.clone()).ok_or("no library is open")?;
                Ok(HostReply::Room(crate::disk_space::read(&dir).is_none_or(|s| s.available > bytes.saturating_add(SPARE_BYTES))))
            }
            HostCall::Received { want, part } => self.place(&want, &part).map(|()| HostReply::Done(Value::Null)),
        }
    }

    fn photo_by_gid(&self, gid: &str) -> Option<PhotoId> {
        match self.library.as_ref()?.sync.as_ref()?.local(gid) {
            Some((Kind::Photo, id)) => Some(PhotoId(id)),
            _ => None,
        }
    }

    fn smart_dir(&self) -> Option<PathBuf> {
        self.media.smart_dir.clone().or_else(|| self.library.as_ref().filter(|l| l.on_disk).map(|l| crate::smart::dir(&l.dir)))
    }

    /// Where a photo's original from computer `peer` goes here.
    fn destination(&self, record: &PeerRecord, photo: &lightcraft_catalog::Photo) -> Option<PathBuf> {
        let lib = self.library.as_ref().filter(|l| l.on_disk)?;
        let root = record.destination.as_ref().map(PathBuf::from).unwrap_or_else(|| lib.dir.join(format!("From {}", safe_component(&record.name))));
        // the folder it was in there, by name only: never a path the other computer chose
        let folder = match &photo.source {
            Source::File { path } => Path::new(path).parent().and_then(|p| p.file_name()).map(|n| safe_component(&n.to_string_lossy())),
            Source::Demo { .. } => None,
        };
        let name = safe_component(&photo.file_name);
        let path = match folder {
            Some(f) if !f.is_empty() => root.join(f).join(name),
            _ => root.join(name),
        };
        path.starts_with(&root).then_some(path)
    }

    /// The files to ask computer `peer` for: for every photo whose file isn't here, its smart preview
    /// (when this computer takes previews from it, or more) or its original (when it takes originals, or
    /// the original was asked for).
    fn needs(&self, peer: &str) -> Vec<(Want, PathBuf)> {
        let Some(record) = self.peers.list().pinned(peer).cloned() else { return Vec::new() };
        let Some(sync) = self.library.as_ref().and_then(|l| l.sync.as_ref()) else { return Vec::new() };
        let smart = self.smart_dir();
        let scope = sync.scope(&self.catalog);
        let mut out = Vec::new();
        for p in self.catalog.photos().filter(|p| !p.local && p.copy_of.is_none() && scope.has_photo(p.id)) {
            let Source::File { path } = &p.source else { continue };
            if Path::new(path).exists() {
                continue;
            }
            let Some(gid) = sync.photo_gid(p.id) else { continue };
            let original = record.content == Content::Originals || self.peers.wanted.contains(&p.id);
            if original && let Some(dest) = self.destination(&record, p) {
                let part = PathBuf::from(format!("{}.part", dest.display()));
                out.push((Want { gid: gid.to_string(), kind: FileKind::Original, offset: transfer::resume_offset(&part) }, part));
            } else if record.content != Content::CatalogOnly
                && let Some(dir) = &smart
                && !crate::smart::file_path(dir, p).exists()
            {
                let part = PathBuf::from(format!("{}.part", crate::smart::sharded_file_path(dir, p).display()));
                out.push((Want { gid: gid.to_string(), kind: FileKind::Preview, offset: transfer::resume_offset(&part) }, part));
            }
        }
        out
    }

    /// Where a file asked for is here, and its size: only the files of shared photos are given.
    fn resolve(&self, want: &Want, scope: Option<&lightcraft_catalog::sync::Scope>) -> Option<(PathBuf, u64)> {
        let id = self.photo_by_gid(&want.gid)?;
        if !scope.is_some_and(|s| s.has_photo(id)) {
            return None;
        }
        let p = self.catalog.photo(id)?;
        let path = match want.kind {
            FileKind::Original => match &p.source {
                Source::File { path } => PathBuf::from(path),
                Source::Demo { .. } => return None,
            },
            FileKind::Preview => crate::smart::file_path(&self.smart_dir()?, p),
        };
        let meta = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
        Some((path, meta.len()))
    }

    /// Put a file that arrived in its place: a smart preview where previews go; an original in the photo's
    /// folder for that computer, the photo pointing at it (never over another file).
    fn place(&mut self, want: &Want, part: &Path) -> std::result::Result<(), String> {
        let id = self.photo_by_gid(&want.gid).ok_or("a photo this library doesn't have")?;
        let photo = self.catalog.photo(id).ok_or("a photo this library doesn't have")?.clone();
        let target = match want.kind {
            FileKind::Preview => crate::smart::sharded_file_path(&self.smart_dir().ok_or("no smart previews in this library")?, &photo),
            FileKind::Original => free_path(&PathBuf::from(part.to_string_lossy().trim_end_matches(".part"))),
        };
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::rename(part, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        if want.kind == FileKind::Original {
            let file_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let op = Op::Relink { id, file_name, source: Source::File { path: target.to_string_lossy().into_owned() }, format: None };
            self.apply_system(op).map_err(|e| e.to_string())?;
            self.peers.wanted.remove(&id);
        }
        self.media.forget(id);
        Ok(())
    }

    // ---- commands

    /// `peer.info`.
    pub fn peer_info(&mut self) -> Result<Value> {
        let sh = self.peer_shared()?;
        self.poll_peers();
        let list = self.peers.list();
        let paired: Vec<Value> = list
            .paired()
            .map(|p| {
                let running = self.peers.running.values().any(|(k, _)| *k == p.key);
                json!({"name": p.name, "fingerprint": unhex(&p.key).map(|k| fingerprint(&k)), "paired": p.paired, "content": p.content.id(), "auto": p.auto, "destination": p.destination, "address": p.address, "lastSync": p.last_sync, "syncing": running})
            })
            .collect();
        let pending: Vec<Value> = self
            .peers
            .pending
            .iter()
            .map(|(id, p)| json!({"id": id, "name": p.name, "fingerprint": unhex(&p.key).map(|k| fingerprint(&k)), "code": p.code, "waitingForYou": p.decide.is_some() && p.outcome.is_none(), "outcome": p.outcome.as_ref().map(|o| o.as_ref().map_or_else(|e| e.clone(), |()| "paired".into()))}))
            .collect();
        Ok(json!({
            "name": list.name(),
            "fingerprint": sh.key.fingerprint(),
            "visible": sh.visible(),
            "visibleFor": sh.visible_until.load(Ordering::Relaxed).saturating_sub(crate::library_sync::system_ms()) / 1000,
            "port": self.peers.listening.as_ref().map(|(_, p)| *p),
            "nearby": self.peers.nearby,
            "paired": paired,
            "pairing": pending,
            "reports": self.peers.reports,
            "pairErrors": self.peers.pair_errors.iter().rev().take(3).collect::<Vec<_>>(),
            "pairErrorCount": self.peers.pair_errors.len(),
            "address": local_address().map(|ip| ip.to_string()),
            "discovering": self.peers.discovery.is_some(),
            "unsynced": self.peer_badge().unsynced,
        }))
    }

    /// `peer.visible`: open (or close) the pairing window.
    pub fn peer_visible(&mut self, on: bool) -> Result<Value> {
        let sh = self.peer_shared()?;
        sh.open_for(if on { PAIR_WINDOW_MS } else { 0 });
        self.peers_tick();
        if on && self.peers.listening.is_none() {
            return Err(EngineError::Other(format!("can't listen for other computers on {}", self.peers.bind)));
        }
        Ok(json!({"visible": on, "port": self.peers.listening.as_ref().map(|(_, p)| *p), "name": sh.name(), "fingerprint": sh.key.fingerprint()}))
    }

    /// `peer.pair`: pair with the computer at `address` (or the nearby one named `instance`); returns the
    /// code to compare once the other computer shows it.
    pub fn peer_pair(&mut self, address: Option<&str>, instance: Option<&str>, wait: bool) -> Result<Value> {
        let sh = self.peer_shared()?;
        if (self.sync_clock)() < self.peers.backoff_until {
            return Err(EngineError::Other("too many failed pairings: wait a minute before trying again".into()));
        }
        let addrs = match (address, instance) {
            (Some(a), _) => parse_address(a).map_err(peer_err)?,
            (None, Some(i)) => self
                .peers
                .nearby
                .iter()
                .find(|n| n.instance == i || n.name == i)
                .map(|n| n.addresses.clone())
                .ok_or_else(|| EngineError::Other(format!("no computer “{i}” nearby")))?,
            (None, None) => return Err(EngineError::Other("give `address` (host:port) or `instance` (peer.nearby)".into())),
        };
        let shared = sh.clone();
        std::thread::Builder::new()
            .name("lightcraft-sync-pair".into())
            .spawn(move || {
                let r = (|| -> lightcraft_peer::Result<()> {
                    let stream = connect(&addrs)?;
                    let reached = stream.peer_addr().ok().map(|a| a.to_string());
                    let mut ch = Channel::initiate(stream, &shared.key)?;
                    ch.send_json(&Msg::Hello { proto: PROTO, name: shared.name(), mode: Mode::Pair, library: None })?;
                    let name = expect(ch.recv_json()?, |m| match m {
                        Msg::Hello { proto: PROTO, name, mode: Mode::Pair, .. } => Some(name),
                        _ => None,
                    })?;
                    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
                    let (id, record) = pair(&mut ch, &shared, true, name, reached)?;
                    let _ = shared.send(Event::Paired { id, record });
                    Ok(())
                })();
                if let Err(e) = r {
                    let id = shared.next();
                    let _ = shared.send(Event::PairFailed { id, why: e.to_string() });
                }
            })
            .map_err(|e| EngineError::Other(format!("can't start pairing: {e}")))?;
        if !wait {
            return Ok(json!({"started": true}));
        }
        // the code comes once both sides have done their part (a few round trips)
        let start = std::time::Instant::now();
        let known: BTreeSet<u64> = self.peers.pending.keys().copied().collect();
        let errors = self.peers.pair_errors.len();
        loop {
            self.poll_peers();
            if let Some((id, p)) = self.peers.pending.iter().find(|(id, _)| !known.contains(id)) {
                return Ok(json!({"id": id, "code": p.code, "name": p.name, "fingerprint": unhex(&p.key).map(|k| fingerprint(&k))}));
            }
            if let Some(why) = self.peers.pair_errors.get(errors) {
                return Err(EngineError::Other(why.clone()));
            }
            if start.elapsed() > Duration::from_secs(30) {
                return Err(EngineError::Other("the other computer didn't answer: is it open for pairing (Pair a Computer…)?".into()));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// `peer.confirmPair`: this owner's answer for pairing `id` (the latest one when not given). With
    /// `wait`, until the other owner answers too.
    pub fn peer_confirm(&mut self, id: Option<u64>, accept: bool, wait: bool) -> Result<Value> {
        self.peer_shared()?;
        self.poll_peers();
        let id = id
            .or_else(|| self.peers.pending.iter().rev().find(|(_, p)| p.decide.is_some()).map(|(id, _)| *id))
            .ok_or_else(|| EngineError::Other("no pairing is waiting for an answer".into()))?;
        let p = self.peers.pending.get_mut(&id).ok_or_else(|| EngineError::Other(format!("no pairing {id}")))?;
        let decide = p.decide.take().ok_or_else(|| EngineError::Other("that pairing was answered already".into()))?;
        let _ = decide.send(accept);
        let start = std::time::Instant::now();
        loop {
            self.poll_peers();
            let outcome = self.peers.pending.get(&id).and_then(|p| p.outcome.clone());
            match outcome {
                Some(Ok(())) => return Ok(json!({"id": id, "paired": true})),
                Some(Err(why)) => return Ok(json!({"id": id, "paired": false, "why": why})),
                None if !wait => return Ok(json!({"id": id, "waiting": true})),
                None if start.elapsed() > pairing::CONFIRM_TIME + Duration::from_secs(10) => {
                    return Ok(json!({"id": id, "paired": false, "why": "no answer"}));
                }
                None => std::thread::sleep(Duration::from_millis(15)),
            }
        }
    }

    /// `peer.sync`: sync the open library with paired computer `device`; with `wait`, until it ends.
    pub fn peer_sync(&mut self, device: &str, address: Option<&str>, wait: bool) -> Result<Value> {
        let record = self.peer_named(device)?;
        let conv = self.start_sync(&record.key, address)?;
        if !wait {
            return Ok(json!({"conversation": conv, "started": true}));
        }
        self.wait_for(conv, Duration::from_secs(3600))
    }

    /// `peer.listen`: answer other computers for `seconds`, or until `syncs` syncs ended (a headless
    /// session's way to be synced with).
    pub fn peer_listen(&mut self, seconds: u64, visible: bool, syncs: Option<usize>) -> Result<Value> {
        let sh = self.peer_shared()?;
        let end = std::time::Instant::now() + Duration::from_secs(seconds.min(3600));
        if visible {
            sh.open_for(seconds.saturating_mul(1000));
        }
        // listening, even with no pairing window: paired computers may sync with this one meanwhile
        if self.peers.listening.is_none() {
            let (stop, port) =
                listen(sh.clone(), &self.peers.bind).map_err(|e| EngineError::Other(format!("can't listen on {}: {e}", self.peers.bind)))?;
            self.peers.listening = Some((stop, port));
        }
        let before = self.peers.reports.len();
        let served = |reports: &[Value]| reports.get(before..).map_or(0, |r| r.iter().filter(|r| r["served"] == json!(true)).count());
        while std::time::Instant::now() < end && syncs.is_none_or(|n| served(&self.peers.reports) < n) {
            self.poll_peers();
            if self.peers.listening.is_none() {
                let (stop, port) = listen(sh.clone(), &self.peers.bind).map_err(|e| EngineError::Other(e.to_string()))?;
                self.peers.listening = Some((stop, port));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(json!({"syncs": self.peers.reports[before.min(self.peers.reports.len())..]}))
    }

    /// [`Self::poll_peers`] for a host's frame loop; whether network sync is busy (listening, pairing or
    /// syncing), so the host keeps asking.
    pub fn poll_peers_active(&mut self) -> bool {
        self.poll_peers();
        self.peers.listening.is_some() || !self.peers.running.is_empty() || self.peers.pending.values().any(|p| p.outcome.is_none())
    }

    /// What a quick-access icon shows of network sync.
    pub fn peer_badge(&self) -> PeerBadge {
        PeerBadge {
            syncing: !self.peers.running.is_empty(),
            asking: self.peers.pending.values().any(|p| p.decide.is_some() && p.outcome.is_none()),
            unsynced: self.library.as_ref().and_then(|l| l.sync.as_ref()).is_some_and(lightcraft_catalog::sync::SyncState::unsynced),
        }
    }

    /// The port this computer listens on, while it does.
    pub fn peer_port(&self) -> Option<u16> {
        self.peers.listening.as_ref().map(|(_, p)| *p)
    }

    /// `peer.set`: rename paired computer `device`, choose what this computer takes from it, where its
    /// files go, whether it syncs automatically.
    pub fn peer_set(
        &mut self,
        device: &str,
        name: Option<&str>,
        content: Option<Content>,
        destination: Option<Option<String>>,
        auto: Option<bool>,
    ) -> Result<Value> {
        let record = self.peer_named(device)?;
        self.peers.edit_list(|l| {
            if let Some(p) = l.get_mut(&record.key) {
                if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty()) {
                    p.name = n.chars().filter(|c| !c.is_control()).take(64).collect();
                }
                if let Some(c) = content {
                    p.content = c;
                }
                if let Some(d) = destination {
                    p.destination = d.filter(|d| !d.trim().is_empty());
                }
                if let Some(a) = auto {
                    p.auto = a;
                }
            }
        })?;
        self.peers.last_auto = 0;
        self.peer_info()
    }

    /// `peer.setName`: the name this computer shows others.
    pub fn peer_set_name(&mut self, name: &str) -> Result<Value> {
        self.peer_shared()?;
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        self.peers.edit_list(|l| l.name = name.trim().to_string())?;
        self.peer_info()
    }

    /// `peer.forget`: forget paired computer `device` (what came from it stays).
    pub fn peer_forget(&mut self, device: &str) -> Result<Value> {
        let record = self.peer_named(device)?;
        self.peers.edit_list(|l| {
            l.forget(&record.key);
        })?;
        Ok(json!({"forgotten": record.name}))
    }

    /// `photo.downloadOriginal`: fetch the originals of `ids` from the paired computers that have them, now
    /// for those on the network (the rest at their next sync).
    pub fn download_originals(&mut self, ids: &[PhotoId]) -> Result<Value> {
        self.peer_shared()?;
        let missing: Vec<PhotoId> = ids
            .iter()
            .copied()
            .filter(|id| self.catalog.photo(*id).is_some_and(|p| matches!(&p.source, Source::File { path } if !Path::new(path).exists())))
            .collect();
        if missing.is_empty() {
            return Ok(json!({"asked": 0, "why": "their files are here already"}));
        }
        self.peers.wanted.extend(missing.iter().copied());
        let peers: Vec<String> = self.peers.list().paired().map(|p| p.key.clone()).collect();
        let mut reports = Vec::new();
        for key in peers {
            if missing.iter().all(|id| !self.peers.wanted.contains(id)) {
                break;
            }
            if let Ok(conv) = self.start_sync(&key, None) {
                reports.push(self.wait_for(conv, Duration::from_secs(3600))?);
            }
        }
        let still: Vec<u64> = missing.iter().filter(|id| self.peers.wanted.contains(id)).map(|id| id.0).collect();
        Ok(json!({"asked": missing.len(), "notYet": still, "syncs": reports}))
    }
}
