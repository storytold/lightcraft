//! A small HTTP/1.1 GET client for model downloads, in pure Rust: `std::net` sockets and, for
//! `https://`, rustls with the RustCrypto provider (`rustls-rustcrypto`; no `ring` or
//! `aws-lc-rs`, so nothing is compiled from C or assembly) and the Mozilla root certificates
//! (`webpki-roots`).
//!
//! Only what a large-file download needs: one request per connection (`Connection: close`),
//! `Range` requests for resuming, redirects (followed by the caller), `Content-Length`,
//! chunked and read-to-close bodies. Every read waits at most `stall` for data and checks the
//! cancel flag at least twice a second, so a dead server or a cancelled download never hangs
//! the downloading thread. No proxies (see docs/ai-masks.md).

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// The URL can't be used (scheme, host, characters).
    BadUrl(String),
    /// Name resolution or connecting failed (or took longer than the connect timeout).
    Connect(String),
    /// No data arrived for the stall timeout.
    Stalled,
    /// The request went past its overall deadline ([`Limits::deadline`]), data arriving or not.
    TooSlow,
    /// The cancel flag was raised.
    Cancelled,
    /// TLS failed (certificate, handshake).
    Tls(String),
    /// The server's response could not be understood.
    Protocol(String),
    /// Any other I/O error.
    Io(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::BadUrl(e) => write!(f, "unusable URL: {e}"),
            HttpError::Connect(e) => write!(f, "could not connect: {e}"),
            HttpError::Stalled => write!(f, "the server stopped sending data"),
            HttpError::TooSlow => write!(f, "the server took too long to answer"),
            HttpError::Cancelled => write!(f, "cancelled"),
            HttpError::Tls(e) => write!(f, "secure connection failed: {e}"),
            HttpError::Protocol(e) => write!(f, "unexpected response: {e}"),
            HttpError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// A parsed `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl Url {
    fn shared(&self) -> craft_http_url::Url {
        craft_http_url::Url { tls: self.tls, host: self.host.clone(), port: self.port, path: self.path.clone() }
    }

    fn from_shared(url: craft_http_url::Url) -> Self {
        Self { tls: url.tls, host: url.host, port: url.port, path: url.path }
    }

    pub fn parse(s: &str) -> Result<Self, HttpError> {
        craft_http_url::Url::parse(s).map(Self::from_shared).map_err(|e| HttpError::BadUrl(e.0))
    }

    /// Resolve a redirect without weakening HTTPS or changing app-owned credential policy.
    pub fn join(&self, location: &str) -> Result<Self, HttpError> {
        self.shared().join(location).map(Self::from_shared).map_err(|e| HttpError::BadUrl(e.0))
    }

    fn host_header(&self) -> String {
        self.shared().host_header()
    }

    /// The URL without its query (which may contain a signed token).
    pub fn display(&self) -> String {
        self.shared().display()
    }
}

/// Timeouts and the cancel flag for one request.
pub struct Limits<'a> {
    pub connect: Duration,
    pub stall: Duration,
    pub cancel: &'a AtomicBool,
    /// When the whole request must be done by (`None`: no limit). The stall timeout restarts with
    /// every byte, so without this a server sending a byte now and then (in headers, chunk sizes,
    /// trailers or the body) could hold one request for as long as it likes.
    pub deadline: Option<Instant>,
}

impl Limits<'_> {
    fn past_deadline(&self) -> bool {
        self.deadline.is_some_and(|d| deadline_clock() >= d)
    }
}

/// The time [`Limits::deadline`] is checked against: now, or in tests the clock set on this thread
/// with [`test_clock::set`], so a test can put a request at its deadline without waiting for it.
fn deadline_clock() -> Instant {
    #[cfg(test)]
    if let Some(t) = test_clock::now() {
        return t;
    }
    Instant::now()
}

#[cfg(test)]
mod test_clock {
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Instant;

    thread_local! {
        static CLOCK: RefCell<Option<Arc<Mutex<Instant>>>> = const { RefCell::new(None) };
    }

    /// The time on this thread's clock, if one was set.
    pub(super) fn now() -> Option<Instant> {
        CLOCK.with(|c| c.borrow().as_ref().map(|t| *t.lock().unwrap_or_else(PoisonError::into_inner)))
    }

    /// Check deadlines on this thread against `clock`, which stands still until another thread moves it.
    pub(super) fn set(clock: Arc<Mutex<Instant>>) {
        CLOCK.with(|c| *c.borrow_mut() = Some(clock));
    }
}

/// How often a blocked read wakes up to check the cancel flag.
const TICK: Duration = Duration::from_millis(250);
/// Longest status line + headers accepted.
const MAX_HEAD: usize = 64 * 1024;
/// Most interim (1xx) responses read before the final one. A server sends one or two (100 Continue, 103 Early
/// Hints); one that keeps sending them would otherwise hold the request in its heads.
const MAX_INTERIM: usize = 16;

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::ClientConnection>, TcpStream),
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, HttpError> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| HttpError::Tls(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Resolve a host name within `deadline`, checking the cancel flag while it runs. The system resolver blocks with no
/// timeout of its own, so it runs on a helper thread (which ends when the resolver returns); a lookup that takes too
/// long is given up on, and Cancel works during it (issue #1532).
fn lookup(
    host: &str,
    resolve: impl FnOnce() -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
    deadline: Instant,
    limits: &Limits,
) -> Result<Vec<SocketAddr>, HttpError> {
    if limits.cancel.load(Ordering::Relaxed) {
        return Err(HttpError::Cancelled);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lc-fetch-lookup".into())
        .spawn(move || {
            let _ = tx.send(resolve());
        })
        .map_err(|e| HttpError::Connect(format!("{host}: {e}")))?;
    loop {
        if limits.cancel.load(Ordering::Relaxed) {
            return Err(HttpError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HttpError::Connect(format!("{host}: the name lookup timed out")));
        }
        match rx.recv_timeout(left.min(TICK)) {
            Ok(r) => return r.map_err(|e| HttpError::Connect(format!("{host}: {e}"))),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(HttpError::Connect(format!("{host}: the name lookup failed"))),
        }
    }
}

/// Connect to the first of `addrs` that answers, all of them together within `deadline` (each used to get the whole
/// connect timeout of its own, issue #1532).
fn connect_any(host: &str, addrs: &[SocketAddr], deadline: Instant, limits: &Limits) -> Result<TcpStream, HttpError> {
    let mut last = format!("{host}: no address");
    for a in addrs {
        if limits.cancel.load(Ordering::Relaxed) {
            return Err(HttpError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HttpError::Connect(format!("{host}: connecting timed out")));
        }
        match TcpStream::connect_timeout(a, left) {
            Ok(s) => return Ok(s),
            Err(e) => last = format!("{host}: {e}"),
        }
    }
    Err(HttpError::Connect(last))
}

impl Stream {
    fn connect(url: &Url, limits: &Limits) -> Result<Stream, HttpError> {
        // the lookup and the connection attempts share one connect timeout
        // the connect timeout, or the request's overall deadline when that comes first
        let deadline = limits.deadline.map_or(Instant::now() + limits.connect, |d| d.min(Instant::now() + limits.connect));
        let too_slow = |e: HttpError| if limits.past_deadline() { HttpError::TooSlow } else { e };
        let (host, port) = (url.host.clone(), url.port);
        let addrs = lookup(&url.host, move || (host.as_str(), port).to_socket_addrs().map(Iterator::collect), deadline, limits).map_err(too_slow)?;
        let sock = connect_any(&url.host, &addrs, deadline, limits).map_err(too_slow)?;
        sock.set_read_timeout(Some(TICK)).map_err(|e| HttpError::Io(e.to_string()))?;
        sock.set_write_timeout(Some(TICK)).map_err(|e| HttpError::Io(e.to_string()))?;
        let _ = sock.set_nodelay(true);
        if !url.tls {
            return Ok(Stream::Plain(sock));
        }
        let name = rustls::pki_types::ServerName::try_from(url.host.clone()).map_err(|e| HttpError::Tls(format!("{}: {e}", url.host)))?;
        let conn = rustls::ClientConnection::new(tls_config()?, name).map_err(|e| HttpError::Tls(e.to_string()))?;
        let mut s = Stream::Tls(Box::new(conn), sock);
        s.handshake(limits)?;
        Ok(s)
    }

    /// Wait for `f` to make progress, retrying timeouts until `stall` passes without any.
    fn retry<T>(limits: &Limits, mut f: impl FnMut() -> std::io::Result<T>) -> Result<T, HttpError> {
        let start = Instant::now();
        loop {
            if limits.cancel.load(Ordering::Relaxed) {
                return Err(HttpError::Cancelled);
            }
            if limits.past_deadline() {
                return Err(HttpError::TooSlow);
            }
            match f() {
                Ok(v) => return Ok(v),
                Err(e) if is_timeout(&e) => {
                    if start.elapsed() >= limits.stall {
                        return Err(HttpError::Stalled);
                    }
                }
                Err(e) if e.kind() == ErrorKind::InvalidData => return Err(HttpError::Tls(e.to_string())),
                Err(e) => return Err(HttpError::Io(e.to_string())),
            }
        }
    }

    fn handshake(&mut self, limits: &Limits) -> Result<(), HttpError> {
        let Stream::Tls(conn, sock) = self else { return Ok(()) };
        // one socket read or write at a time (not complete_io, which loops inside), so the
        // deadline and cancel flag are checked between every step
        while conn.is_handshaking() {
            while conn.wants_write() {
                Self::retry(limits, || conn.write_tls(sock))?;
            }
            if conn.is_handshaking() && conn.wants_read() {
                if Self::retry(limits, || conn.read_tls(sock))? == 0 {
                    return Err(HttpError::Tls("connection closed during the handshake".into()));
                }
                conn.process_new_packets().map_err(|e| HttpError::Tls(e.to_string()))?;
            }
        }
        while conn.wants_write() {
            Self::retry(limits, || conn.write_tls(sock))?;
        }
        Ok(())
    }

    fn write_all(&mut self, data: &[u8], limits: &Limits) -> Result<(), HttpError> {
        match self {
            Stream::Plain(sock) => {
                let mut rest = data;
                while !rest.is_empty() {
                    let n = Self::retry(limits, || sock.write(rest))?;
                    if n == 0 {
                        return Err(HttpError::Io("connection closed while sending the request".into()));
                    }
                    rest = rest.get(n..).unwrap_or_default();
                }
                Ok(())
            }
            Stream::Tls(conn, sock) => {
                // buffered by rustls, then sent as TLS records
                conn.writer().write_all(data).map_err(|e| HttpError::Tls(e.to_string()))?;
                while conn.wants_write() {
                    Self::retry(limits, || conn.write_tls(sock))?;
                }
                Ok(())
            }
        }
    }

    /// Read some bytes (0 at the end of the stream), waiting at most `stall` for them.
    fn read(&mut self, buf: &mut [u8], limits: &Limits) -> Result<usize, HttpError> {
        match self {
            Stream::Plain(sock) => Self::retry(limits, || sock.read(buf)),
            Stream::Tls(conn, sock) => {
                let start = Instant::now();
                loop {
                    if limits.cancel.load(Ordering::Relaxed) {
                        return Err(HttpError::Cancelled);
                    }
                    if limits.past_deadline() {
                        return Err(HttpError::TooSlow);
                    }
                    match conn.reader().read(buf) {
                        Ok(n) => return Ok(n),
                        // closed without close_notify: an attacker on the path can cut a TLS stream at will, so this is
                        // never a clean end (a body whose length is known is complete before any further read)
                        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Err(HttpError::Protocol(TRUNCATED.into())),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(e) => return Err(HttpError::Tls(e.to_string())),
                    }
                    // no plaintext buffered: more TLS records from the socket
                    match conn.read_tls(sock) {
                        Ok(0) => return Err(HttpError::Protocol(TRUNCATED.into())),
                        Ok(_) => {
                            conn.process_new_packets().map_err(|e| HttpError::Tls(e.to_string()))?;
                            while conn.wants_write() {
                                Self::retry(limits, || conn.write_tls(sock))?;
                            }
                        }
                        Err(e) if is_timeout(&e) => {
                            if start.elapsed() >= limits.stall {
                                return Err(HttpError::Stalled);
                            }
                        }
                        Err(e) => return Err(HttpError::Io(e.to_string())),
                    }
                }
            }
        }
    }
}

/// The connection with a read buffer (headers and chunk sizes are read line by line).
struct Conn {
    stream: Stream,
    buf: Vec<u8>,
    pos: usize,
}

impl Conn {
    fn fill(&mut self, limits: &Limits) -> Result<usize, HttpError> {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        let mut tmp = [0u8; 64 * 1024];
        let n = self.stream.read(&mut tmp, limits)?;
        self.buf.extend_from_slice(tmp.get(..n).unwrap_or_default());
        Ok(n)
    }

    /// One line without its CRLF; at most `max` bytes.
    fn line(&mut self, max: usize, limits: &Limits) -> Result<String, HttpError> {
        loop {
            let avail = self.buf.get(self.pos..).unwrap_or_default();
            if let Some(i) = avail.iter().position(|b| *b == b'\n') {
                let line = avail.get(..i).unwrap_or_default();
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let s = String::from_utf8_lossy(line).into_owned();
                self.pos = self.pos.saturating_add(i + 1);
                return Ok(s);
            }
            if avail.len() > max {
                return Err(HttpError::Protocol("header line too long".into()));
            }
            // keep the partial line, read more after it
            if self.pos > 0 {
                self.buf.drain(..self.pos.min(self.buf.len()));
                self.pos = 0;
            }
            let mut tmp = [0u8; 16 * 1024];
            let n = self.stream.read(&mut tmp, limits)?;
            if n == 0 {
                return Err(HttpError::Protocol("connection closed in the middle of the response".into()));
            }
            self.buf.extend_from_slice(tmp.get(..n).unwrap_or_default());
        }
    }

    /// Up to `out.len()` body bytes (0 at the end of the stream).
    fn read(&mut self, out: &mut [u8], limits: &Limits) -> Result<usize, HttpError> {
        if self.pos >= self.buf.len() && self.fill(limits)? == 0 {
            return Ok(0);
        }
        let avail = self.buf.get(self.pos..).unwrap_or_default();
        let n = avail.len().min(out.len());
        if let (Some(dst), Some(src)) = (out.get_mut(..n), avail.get(..n)) {
            dst.copy_from_slice(src);
        }
        self.pos = self.pos.saturating_add(n);
        Ok(n)
    }
}

/// A response's status, headers and body.
pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    conn: Conn,
    body: BodyMode,
}

enum BodyMode {
    Length(u64),
    Chunked { left: u64, done: bool },
    Close,
    Done,
}

impl Response {
    /// The first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Every header named `name` (case-insensitive), in the order received: a list header such as
    /// `Cache-Control` may come in several lines.
    pub fn header_all(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }

    /// The body's length when the server announced it.
    pub fn content_length(&self) -> Option<u64> {
        match self.body {
            BodyMode::Length(n) => Some(n),
            _ => None,
        }
    }

    /// Read body bytes into `out` (0 at the end of the body).
    pub fn read(&mut self, out: &mut [u8], limits: &Limits) -> Result<usize, HttpError> {
        match &mut self.body {
            BodyMode::Done => Ok(0),
            BodyMode::Length(left) => {
                if *left == 0 {
                    self.body = BodyMode::Done;
                    return Ok(0);
                }
                let want = usize::try_from(*left).unwrap_or(usize::MAX).min(out.len());
                let n = self.conn.read(out.get_mut(..want).unwrap_or_default(), limits)?;
                if n == 0 {
                    return Err(HttpError::Protocol("the connection closed before the end of the file".into()));
                }
                *left = left.saturating_sub(n as u64);
                Ok(n)
            }
            BodyMode::Close => {
                let n = self.conn.read(out, limits)?;
                if n == 0 {
                    self.body = BodyMode::Done;
                }
                Ok(n)
            }
            BodyMode::Chunked { left, done } => {
                if *done {
                    return Ok(0);
                }
                if *left == 0 {
                    let line = self.conn.line(1024, limits)?;
                    let hex = line.split(';').next().unwrap_or_default().trim();
                    let size = if hex.bytes().all(|b| b.is_ascii_hexdigit()) { u64::from_str_radix(hex, 16).ok() } else { None }
                        .ok_or_else(|| HttpError::Protocol(format!("bad chunk size `{hex}`")))?;
                    if size == 0 {
                        // trailers, up to the empty line
                        let mut n = 0;
                        while !self.conn.line(MAX_HEAD, limits)?.is_empty() {
                            n += 1;
                            if n > 100 {
                                return Err(HttpError::Protocol("too many trailers".into()));
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                    *left = size;
                }
                let want = usize::try_from(*left).unwrap_or(usize::MAX).min(out.len());
                let n = self.conn.read(out.get_mut(..want).unwrap_or_default(), limits)?;
                if n == 0 {
                    return Err(HttpError::Protocol("the connection closed in the middle of a chunk".into()));
                }
                *left = left.saturating_sub(n as u64);
                if *left == 0 && !self.conn.line(16, limits)?.is_empty() {
                    return Err(HttpError::Protocol("missing CRLF after a chunk".into()));
                }
                Ok(n)
            }
        }
    }
}

const TRUNCATED: &str = "the connection closed without a TLS close_notify: the response may be truncated";

/// Send `GET url` with extra `headers` and read the status line and headers. A `User-Agent` among
/// `headers` replaces the default `LightCraft/<version>` (it is sent once either way: the OSM tile
/// policy asks for one distinct User-Agent).
pub fn get(url: &Url, headers: &[(&str, String)], limits: &Limits) -> Result<Response, HttpError> {
    // `path` and `host` are public fields: nothing that could end the request line or a header may reach the wire
    let plain = |s: &str| !s.bytes().any(|b| b <= 0x20 || b == 0x7f);
    if !url.path.starts_with('/') || !plain(&url.path) || !plain(&url.host) {
        return Err(HttpError::BadUrl("the path must start with '/', and the host and path must have no space or control character".into()));
    }
    let mut req = format!("GET {} HTTP/1.1\r\nHost: {}\r\n", url.path, url.host_header());
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        req.push_str(&format!("User-Agent: LightCraft/{}\r\n", env!("CARGO_PKG_VERSION")));
    }
    req.push_str("Accept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n");
    for (k, v) in headers {
        if v.chars().any(|c| c == '\r' || c == '\n') || k.chars().any(|c| c == '\r' || c == '\n' || c == ':') {
            return Err(HttpError::BadUrl("header with a line break".into()));
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut stream = Stream::connect(url, limits)?;
    stream.write_all(req.as_bytes(), limits)?;
    let mut conn = Conn { stream, buf: Vec::new(), pos: 0 };
    let mut interim = 0;
    let (status, headers) = loop {
        let status_line = conn.line(MAX_HEAD, limits)?;
        let mut parts = status_line.split_whitespace();
        let version = parts.next().unwrap_or_default();
        if !version.starts_with("HTTP/1.") {
            return Err(HttpError::Protocol(format!("not an HTTP/1.x response: {}", status_line.chars().take(60).collect::<String>())));
        }
        let status = parts.next().and_then(|s| s.parse::<u16>().ok()).ok_or_else(|| HttpError::Protocol("bad status line".into()))?;
        let mut headers = Vec::new();
        let mut total = status_line.len();
        loop {
            let line = conn.line(MAX_HEAD, limits)?;
            if line.is_empty() {
                break;
            }
            total = total.saturating_add(line.len());
            if total > MAX_HEAD || headers.len() > 200 {
                return Err(HttpError::Protocol("response headers too large".into()));
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        if (100..200).contains(&status) && status != 101 {
            interim += 1;
            if interim > MAX_INTERIM {
                return Err(HttpError::Protocol(format!("more than {MAX_INTERIM} interim (1xx) responses")));
            }
            continue;
        }
        break (status, headers);
    };
    let find = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let body = if status == 204 || status == 304 || (100..200).contains(&status) {
        BodyMode::Done
    } else if find("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        BodyMode::Chunked { left: 0, done: false }
    } else if let Some(n) = find("content-length") {
        // RFC 9110: `1*DIGIT`; `u64::from_str` alone would also take a leading '+'
        let v = n.trim();
        let len = if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) { v.parse::<u64>().ok() } else { None };
        BodyMode::Length(len.ok_or_else(|| HttpError::Protocol(format!("bad Content-Length `{n}`")))?)
    } else {
        BodyMode::Close
    };
    Ok(Response { status, headers, conn, body })
}

#[cfg(test)]
mod tests_connect {
    use super::*;

    fn limits(cancel: &AtomicBool) -> Limits<'_> {
        Limits { connect: Duration::from_millis(300), stall: Duration::from_secs(1), cancel, deadline: None }
    }

    /// Limits a loaded machine can't reach, for tests of what a server sends rather than of time: a
    /// client starved past [`limits`] gives up, which such a test would take for a bug.
    fn patient(cancel: &AtomicBool) -> Limits<'_> {
        Limits { connect: Duration::from_secs(60), stall: Duration::from_secs(60), ..limits(cancel) }
    }

    /// A server that trickles bytes (one per 100 ms) is stopped at the request's deadline instead of
    /// holding it for as long as it likes: the request ends while the server is still sending. The
    /// deadline is checked against a clock the test holds still, short of the deadline until the
    /// server has sent a few bytes, then exactly at it: a client that lets any time pass the deadline,
    /// or stops before it, fails however fast or loaded the machine is. Every other limit is one only
    /// a hang reaches ([`patient`]).
    #[test]
    fn a_trickling_server_is_stopped_at_the_deadline() {
        use std::io::{BufRead, Write};
        use std::sync::Mutex;
        use std::sync::mpsc::channel;
        // bytes the client reads before its deadline
        const BEFORE: usize = 5;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // once it has the request, trickles until the client hangs up or the test stops it; says
        // after BEFORE bytes, and at the end whether it saw the hang-up
        let (sent, has_sent) = channel();
        let (ended, has_ended) = channel();
        // stops the server when the test ends, passed or failed, so it never trickles on
        struct Stop(Arc<AtomicBool>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let stop = Stop(Arc::new(AtomicBool::new(false)));
        let stopped = stop.0.clone();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else { return };
            let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
            let mut request = std::io::BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                match request.read_line(&mut line) {
                    Ok(n) if n > 0 && !line.trim().is_empty() => continue,
                    // the blank line ending the head
                    Ok(n) if n > 0 => break,
                    _ => return,
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n");
            for n in 0.. {
                if stopped.load(Ordering::SeqCst) {
                    let _ = ended.send(false);
                    return;
                }
                if s.write_all(b"X").is_err() {
                    let _ = ended.send(true);
                    return;
                }
                if n == BEFORE {
                    let _ = sent.send(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        // a deadline no real clock reaches in this test, on a clock that stands still before it
        let deadline = Instant::now() + Duration::from_secs(3_600);
        let clock = Arc::new(Mutex::new(deadline - Duration::from_secs(1)));
        let client_clock = clock.clone();
        let (done, has_done) = channel();
        std::thread::spawn(move || {
            test_clock::set(client_clock);
            let cancel = AtomicBool::new(false);
            let limits = Limits { deadline: Some(deadline), ..patient(&cancel) };
            let url = Url::parse(&format!("http://127.0.0.1:{port}/t")).unwrap();
            let _ = done.send(get(&url, &[], &limits).err());
        });
        // the client keeps reading while its clock is short of the deadline
        has_sent.recv_timeout(Duration::from_secs(60)).expect("the server had the request and sent its first bytes");
        assert!(has_done.try_recv().is_err(), "the client gave up before its deadline");
        *clock.lock().unwrap() = deadline;
        // the client stops at its next check of the clock (at least every TICK); the server, which
        // never stops by itself, is stopped only after this watchdog, so a client that waits for it
        // can't pass
        let r = has_done.recv_timeout(Duration::from_secs(60));
        if r.is_err() {
            drop(stop);
        }
        let r = r.expect("the client stopped at its deadline while the server was still sending");
        assert!(matches!(r, Some(HttpError::TooSlow)), "{r:?}");
        let hung_up = has_ended.recv_timeout(Duration::from_secs(60)).expect("the server ends");
        assert!(hung_up, "the client hung up while the server was still trickling");
    }

    /// A server that answers with interim (1xx) heads one after another is refused after a few, rather than kept
    /// reading heads for as long as it sends them (issue #5372); a couple of Early Hints are still followed.
    #[test]
    fn endless_interim_responses_are_refused() {
        use std::io::{BufRead, Write};
        let serve = |interim: usize| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                let mut request = std::io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                while request.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                    line.clear();
                }
                for _ in 0..interim {
                    if s.write_all(b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\n\r\n").is_err() {
                        return;
                    }
                }
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            });
            let cancel = AtomicBool::new(false);
            let url = Url::parse(&format!("http://127.0.0.1:{port}/t")).unwrap();
            let r = get(&url, &[], &patient(&cancel)).map(|r| r.status);
            // a client that never connected leaves the server waiting to accept: wake it, or the join hangs
            drop(std::net::TcpStream::connect(("127.0.0.1", port)));
            let _ = server.join();
            r
        };
        assert_eq!(serve(2).unwrap(), 200, "a couple of Early Hints, then the response");
        let r = serve(10_000);
        assert!(matches!(&r, Err(HttpError::Protocol(m)) if m.contains("interim")), "{r:?}");
    }

    /// A name lookup that hangs is given up on at the connect timeout, and Cancel stops it at once (issue #1532):
    /// both return while the resolver is still blocked.
    #[test]
    fn a_hung_name_lookup_times_out_and_can_be_cancelled() {
        use std::sync::mpsc::{Receiver, Sender, channel};
        /// A resolver that says when it starts, then blocks until released (or 10 s, far past the
        /// deadlines below, pass), then says it ended.
        fn hung(started: Sender<()>, release: Receiver<()>, ended: Sender<()>) -> impl FnOnce() -> std::io::Result<Vec<SocketAddr>> + Send + 'static {
            move || {
                let _ = started.send(());
                let _ = release.recv_timeout(Duration::from_secs(10));
                let _ = ended.send(());
                Ok(Vec::new())
            }
        }
        let cancel = AtomicBool::new(false);
        let (started, has_started) = channel();
        let (release, released) = channel();
        let (ended, has_ended) = channel();
        let r = lookup("slow.example", hung(started.clone(), released, ended.clone()), Instant::now() + Duration::from_millis(300), &limits(&cancel));
        assert!(matches!(&r, Err(HttpError::Connect(m)) if m.contains("timed out")), "{r:?}");
        assert!(has_ended.try_recv().is_err(), "returned while the resolver was still blocked");
        drop(release);
        has_ended.recv_timeout(Duration::from_secs(60)).unwrap();
        has_started.recv_timeout(Duration::from_secs(60)).unwrap();
        // Cancel while the lookup is waiting on the resolver, not before it starts
        let (release, released) = channel();
        let (r, has_started) = std::thread::scope(|scope| {
            let canceller = scope.spawn(|| {
                has_started.recv_timeout(Duration::from_secs(60)).unwrap();
                cancel.store(true, Ordering::Relaxed);
                has_started
            });
            let r = lookup("slow.example", hung(started, released, ended.clone()), Instant::now() + Duration::from_secs(600), &limits(&cancel));
            (r, canceller.join().unwrap())
        });
        assert!(matches!(r, Err(HttpError::Cancelled)), "{r:?}");
        assert!(has_ended.try_recv().is_err(), "returned while the resolver was still blocked");
        drop(release);
        has_ended.recv_timeout(Duration::from_secs(60)).unwrap();
        drop(has_started);
        // and a lookup asked for after Cancel doesn't start: the resolver is dropped (by the lookup, or by its
        // thread once it has run) without having run
        struct Dropped(Sender<()>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let ran = Arc::new(AtomicBool::new(false));
        let (dropped, has_dropped) = channel();
        let (r, guard) = (ran.clone(), Dropped(dropped));
        let resolve = move || {
            let _guard = &guard;
            r.store(true, Ordering::SeqCst);
            Ok(Vec::new())
        };
        assert!(matches!(lookup("slow.example", resolve, Instant::now() + Duration::from_secs(30), &limits(&cancel)), Err(HttpError::Cancelled)));
        has_dropped.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(!ran.load(Ordering::SeqCst), "the resolver never ran");
        // a lookup that answers is used
        let cancel = AtomicBool::new(false);
        let local: SocketAddr = "127.0.0.1:9".parse().unwrap();
        assert_eq!(lookup("local", move || Ok(vec![local]), Instant::now() + Duration::from_secs(5), &limits(&cancel)).unwrap(), [local]);
    }

    /// An address on this machine that takes connections but never answers them: a listener whose
    /// accept queue is full (nothing accepts), so a new connection's handshake is never answered.
    /// `None` where the system refuses those at once instead; anything else that keeps the queue from
    /// filling fails the test, so it is never skipped unseen.
    fn unanswered_address() -> Option<(std::net::TcpListener, Vec<TcpStream>, SocketAddr)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local listener");
        let addr = listener.local_addr().expect("the listener's address");
        let refused = |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset);
        let mut queued = Vec::new();
        for _ in 0..4096 {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
                Ok(s) => queued.push(s),
                // the queue is full when a second try hangs too; one that works was a slow connect on a busy
                // machine, so go on filling
                Err(e) if is_timeout(&e) => match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
                    Ok(s) => queued.push(s),
                    Err(e) if is_timeout(&e) => return Some((listener, queued, addr)),
                    Err(e) if refused(&e) => return None,
                    Err(e) => panic!("connection {} to a full queue: {e}", queued.len()),
                },
                Err(e) if refused(&e) => return None,
                Err(e) => panic!("connection {}: {e}", queued.len()),
            }
        }
        panic!("{} connections were taken and the accept queue never filled", queued.len())
    }

    /// Several addresses that don't answer share one deadline instead of each getting the full timeout
    /// (or what was left of the deadline when the first began).
    #[test]
    fn addresses_share_one_connect_deadline() {
        let Some((_listener, _queued, addr)) = unanswered_address() else {
            lightcraft_testkit::skip!(System, "connections to a full accept queue are refused here, not left unanswered");
            return;
        };
        // sharing the deadline, all the addresses together take it once; a budget per address (the
        // deadline, or the connect timeout, each) takes ADDRS times as long
        const ADDRS: u32 = 10;
        let deadline = Duration::from_millis(1500);
        let (done, has_done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let limits = Limits { connect: deadline * ADDRS, ..limits(&cancel) };
            let t = Instant::now();
            let r = connect_any("unanswered", &vec![addr; ADDRS as usize], Instant::now() + deadline, &limits);
            let _ = done.send((r.err(), t.elapsed()));
        });
        // fail at half of that, without waiting for it
        let half = deadline * ADDRS / 2;
        let (r, took) = has_done.recv_timeout(half).expect("the addresses shared one deadline");
        // timed out, not refused: refusals come at once even with a budget per address
        assert!(matches!(&r, Some(HttpError::Connect(m)) if m.contains("timed out")) && took < half, "{r:?} {took:?}");
    }

    /// A `Url` built by hand cannot put a line break or space into the request line or the Host header.
    #[test]
    fn a_path_or_host_with_a_line_break_is_refused_before_connecting() {
        let cancel = AtomicBool::new(false);
        for (host, path) in [("example.com", "/a b"), ("example.com", "/a\r\nX: y"), ("example.com", "a"), ("ex\r\nample", "/")] {
            let url = Url { tls: false, host: host.into(), port: 9, path: path.into() };
            assert!(matches!(get(&url, &[], &limits(&cancel)), Err(HttpError::BadUrl(_))), "{host:?} {path:?}");
        }
    }

    /// Content-Length is `1*DIGIT`: a sign, hex prefix, trailing junk or empty value is refused, not read as a length.
    #[test]
    fn signed_or_malformed_content_length_is_refused() {
        for value in ["+3", "-3", "3x", "", "0x10", "+0"] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {value}\r\n\r\nabc").as_bytes());
            });
            let cancel = AtomicBool::new(false);
            let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
            let r = get(&url, &[], &patient(&cancel));
            drop(std::net::TcpStream::connect(("127.0.0.1", port)));
            match r {
                Err(HttpError::Protocol(m)) => assert!(m.contains("bad Content-Length"), "{value:?}: {m}"),
                Err(e) => panic!("{value:?}: unexpected error {e:?}"),
                Ok(r) => panic!("{value:?}: malformed Content-Length accepted (status {})", r.status),
            }
            server.join().unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragment_only_or_empty_location_keeps_file_name_and_query() {
        let base = Url::parse("https://a.example/x/y/file?q").unwrap();
        for l in ["#top", "", "  "] {
            let u = base.join(l).unwrap();
            assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (true, "a.example", 443, "/x/y/file?q"), "{l:?}");
        }
    }

    #[test]
    fn rejects_oversized_and_control_character_urls() {
        let base = Url::parse("https://example.com/path").unwrap();
        assert!(base.join(&format!("#{}", "x".repeat(16 * 1024))).is_err());
        assert!(Url::parse(&format!("https://example.com/{}", "x".repeat(16 * 1024))).is_err());
        assert!(Url::parse("https://example.com/x?secret=abc\r\nInjected: 1").is_err());
    }

    #[test]
    fn join_query_only_keeps_file_name() {
        let u = Url::parse("https://a.example/x/y/file?q=1").unwrap();
        assert_eq!(u.join("?page=2").unwrap().path, "/x/y/file?page=2");
    }

    #[test]
    fn join_removes_dot_segments() {
        let base = Url::parse("https://a.example/x/y/file").unwrap();
        for (loc, want) in
            [("../z", "/x/z"), ("./z", "/x/y/z"), ("../../../z", "/z"), ("/a/./b/../c", "/a/c"), ("../z?q=1", "/x/z?q=1"), ("..", "/x/")]
        {
            assert_eq!(base.join(loc).unwrap().path, want, "{loc}");
        }
    }

    #[test]
    fn url_scheme_is_matched_case_insensitively() {
        let u = Url::parse("HTTPS://A.example/z").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (true, "a.example", 443, "/z"));
        assert!(Url::parse("Http://a.example/").is_ok());
        let j = Url::parse("https://a.example/start").unwrap().join("HTTPS://cdn.example/file").unwrap();
        assert_eq!((j.tls, j.host.as_str(), j.path.as_str()), (true, "cdn.example", "/file"));
    }

    #[test]
    fn parses_urls() {
        let u = Url::parse("https://cdn.example.com/models/sam3/model.safetensors?sig=1#x").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (true, "cdn.example.com", 443, "/models/sam3/model.safetensors?sig=1"));
        assert_eq!(u.display(), "https://cdn.example.com/models/sam3/model.safetensors");
        let u = Url::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!((u.tls, u.port, u.path.as_str()), (false, 8080, "/"));
        let u = Url::parse("http://[::1]:9/a").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 9));
        for bad in ["ftp://x/y", "https://", "https://a b/", "https://u:p@h/", "http://h:0/", "http://h:99999/", "https://h/\r\nX: y", "file:///etc"]
        {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_signed_ports() {
        for bad in ["http://example.com:+80/x", "http://example.com:-80/x", "http://[::1]:+80/x"] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
        assert!(Url::parse("http://a.test/").unwrap().join("http://example.com:+80/x").is_err());
        assert_eq!(Url::parse("http://example.com:80/x").unwrap().port, 80);
    }

    #[test]
    fn rejects_text_after_a_bracketed_ipv6_host() {
        for bad in ["http://[::1]junk/x", "https://[::1]junk/x", "http://[::1]8080/x", "http://[::1]8080"] {
            assert!(matches!(Url::parse(bad), Err(HttpError::BadUrl(_))), "{bad}");
        }
        let u = Url::parse("http://[::1]:8080/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 8080));
        let u = Url::parse("http://[::1]/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 80));
    }

    #[test]
    fn resolves_redirects() {
        let u = Url::parse("https://a.example/x/y/file?q").unwrap();
        assert_eq!(u.join("https://b.example/z").unwrap().host, "b.example");
        assert_eq!(u.join("/root").unwrap().path, "/root");
        assert_eq!(u.join("other").unwrap().path, "/x/y/other");
        assert_eq!(u.join("//c.example/p").unwrap().host, "c.example");
        assert!(u.join("ftp://nope").is_err());
        // no downgrade from https to http, however the redirect is written
        assert!(u.join("http://a.example/z").is_err());
        let plain = Url::parse("http://127.0.0.1:8080/a").unwrap();
        assert!(!plain.join("http://127.0.0.1:9/b").unwrap().tls);
        assert!(plain.join("https://b.example/z").unwrap().tls);
    }

    #[test]
    fn the_tls_config_builds_with_the_pure_rust_provider() {
        assert!(tls_config().is_ok());
    }
}
