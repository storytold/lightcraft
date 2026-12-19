//! A small HTTP/1.1 client for model downloads, uploads and plain-JSON APIs (e.g. a photo
//! server's `x-api-key` endpoints), in pure Rust: `std::net` sockets and, for
//! `https://`, rustls with the RustCrypto provider (`rustls-rustcrypto`; no `ring` or
//! `aws-lc-rs`, so nothing is compiled from C or assembly) and the Mozilla root certificates
//! (`webpki-roots`).
//!
//! Only what such clients need: one request per connection (`Connection: close`), `Range`
//! requests for resuming, a fixed-length request body announced with `Content-Length`
//! (`POST`/`PUT`, e.g. a form upload), redirects (followed by the caller), `Content-Length`,
//! chunked and read-to-close bodies. Every read and write waits at most `stall` for progress and
//! checks the cancel flag at least twice a second, so a dead server or a cancelled transfer never
//! hangs the calling thread. No proxies (see docs/ai-masks.md).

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
    /// TLS certificate validation failed (untrusted, expired, wrong name…).
    TlsCertificate(String),
    /// Any other TLS failure (protocol, handshake, framing).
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
            HttpError::TlsCertificate(e) | HttpError::Tls(e) => write!(f, "secure connection failed: {e}"),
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
/// Total bytes of interim status lines and headers accepted before the final response.
const MAX_INTERIM_BYTES: usize = 64 * 1024;

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::ClientConnection>, TcpStream),
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

#[cfg(test)]
thread_local! {
    /// Roots a test trusts on its own thread in place of the public ones (its test CA), so it can talk TLS to a local
    /// server; per thread, so tests running side by side never see each other's, and cleared again by the guard
    /// `tests_tls::trust_test_ca` returns.
    static TEST_ROOTS: std::cell::RefCell<Option<rustls::RootCertStore>> = const { std::cell::RefCell::new(None) };
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, HttpError> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    #[cfg(test)]
    let roots = TEST_ROOTS.with(|r| r.borrow().clone()).unwrap_or(roots);
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Keep a certificate-validation failure distinguishable from a protocol failure: the caller may
/// have useful certificate-specific advice, which must not be attached to every TLS error.
fn tls_error(e: rustls::Error) -> HttpError {
    let why = e.to_string();
    match e {
        rustls::Error::InvalidCertificate(_) => HttpError::TlsCertificate(why),
        _ => HttpError::Tls(why),
    }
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
        let conn = rustls::ClientConnection::new(tls_config()?, name).map_err(tls_error)?;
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
                conn.process_new_packets().map_err(tls_error)?;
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
                // buffered by rustls, then sent as TLS records. rustls holds back what its own
                // buffer can't fit, so a body larger than that must be sent in parts, draining the
                // TLS output between writes (a plain `writer().write_all` would stall on a full
                // buffer). That also means a large upload is never held twice in memory, and the
                // cancel flag is checked as it goes.
                let mut rest = data;
                while !rest.is_empty() {
                    let n = conn.writer().write(rest).map_err(|e| HttpError::Tls(e.to_string()))?;
                    if n == 0 {
                        return Err(HttpError::Io("TLS connection accepted no request bytes".into()));
                    }
                    while conn.wants_write() {
                        Self::retry(limits, || conn.write_tls(sock))?;
                    }
                    rest = rest.get(n..).unwrap_or_default();
                }
                Ok(())
            }
        }
    }

    /// Read some bytes (0 at the end of the stream), waiting at most `stall` for them.
    fn read(&mut self, buf: &mut [u8], limits: &Limits) -> Result<usize, HttpError> {
        match self {
            Stream::Plain(sock) => {
                let n = Self::retry(limits, || sock.read(buf))?;
                // A blocking read that returned after the flag was raised must not leak data
                // into the caller: Cancel stops the transfer, it does not keep one more chunk.
                if limits.cancel.load(Ordering::Relaxed) {
                    return Err(HttpError::Cancelled);
                }
                Ok(n)
            }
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
                            conn.process_new_packets().map_err(tls_error)?;
                            // send what TLS has to send (an answer to a key update…) while the socket takes it, but
                            // never wait on it or fail on it here: after a refused upload (413, 401…) the rest of
                            // the abandoned body is still queued and the server reads no more (or has closed its
                            // side), and either would hide its answer behind the broken send. What is left is tried
                            // again with the next read; the reading itself says when the connection is gone.
                            while conn.wants_write() {
                                if !matches!(conn.write_tls(sock), Ok(n) if n > 0) {
                                    break;
                                }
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

    /// The whole body, refused when it grows past `max` bytes (an API answer, not a download).
    pub fn read_to_end(&mut self, max: usize, limits: &Limits) -> Result<Vec<u8>, HttpError> {
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = self.read(&mut buf, limits)?;
            if n == 0 {
                return Ok(out);
            }
            if out.len().saturating_add(n) > max {
                return Err(HttpError::Protocol(format!("response larger than {max} bytes")));
            }
            out.extend_from_slice(buf.get(..n).unwrap_or_default());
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

/// Read one status line and its headers (bounded by [`MAX_HEAD`]). Returns the status, the
/// headers, and the head's size in bytes including its line endings.
fn read_head(conn: &mut Conn, limits: &Limits) -> Result<(u16, Vec<(String, String)>, usize), HttpError> {
    let status_line = conn.line(MAX_HEAD, limits)?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(HttpError::Protocol(format!("not an HTTP/1.x response: {}", status_line.chars().take(60).collect::<String>())));
    }
    let status = parts.next().and_then(|s| s.parse::<u16>().ok()).ok_or_else(|| HttpError::Protocol("bad status line".into()))?;
    let mut headers = Vec::new();
    let mut total = status_line.len();
    let mut bytes = status_line.len().saturating_add(2);
    loop {
        let line = conn.line(MAX_HEAD, limits)?;
        if line.is_empty() {
            break;
        }
        total = total.saturating_add(line.len());
        bytes = bytes.saturating_add(line.len()).saturating_add(2);
        if total > MAX_HEAD || headers.len() > 200 {
            return Err(HttpError::Protocol("response headers too large".into()));
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((status, headers, bytes.saturating_add(2)))
}

/// Send one request with extra `headers` and an optional fixed-length `body`, then read the status
/// line and headers. `method` must be a plain token, and a body is announced with
/// `Content-Length`, so what the caller caps is what a server gets. A `User-Agent` among
/// `headers` replaces the default `LightCraft/<version>` (it is sent once either way: the OSM tile
/// policy asks for one distinct User-Agent). `Content-Length` and `Transfer-Encoding` are the
/// request builder's alone: a caller supplying either is refused. A server that answers before
/// the whole body went (413, 401…) and stops reading gets its answer returned, not the broken
/// send.
pub fn request(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, limits: &Limits) -> Result<Response, HttpError> {
    request_checked(method, url, headers, body, limits).map_err(|e| e.error)
}

fn request_checked(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, limits: &Limits) -> Result<Response, PostError> {
    let (status, headers, conn, sent) = send_and_read_head(method, url, headers, body, limits).map_err(|(error, sent)| PostError { error, sent })?;
    let find = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let body = if status == 204 || status == 304 || status == 101 || method == "HEAD" {
        // HEAD answers carry no body, whatever a Content-Length says (RFC 9110 §9.3.2); 101 has
        // switched to another protocol, so there is no HTTP body to read either.
        BodyMode::Done
    } else if find("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        BodyMode::Chunked { left: 0, done: false }
    } else if let Some(n) = find("content-length") {
        // RFC 9110: `1*DIGIT`; `u64::from_str` alone would also take a leading '+'
        let v = n.trim();
        let len = if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) { v.parse::<u64>().ok() } else { None };
        BodyMode::Length(len.ok_or_else(|| PostError { error: HttpError::Protocol(format!("bad Content-Length `{n}`")), sent })?)
    } else {
        BodyMode::Close
    };
    Ok(Response { status, headers, conn, body })
}

/// Connect, send the request and read the final status and headers, with whether the whole request
/// had been written. An error comes with whether the whole request had been written before it.
#[allow(clippy::type_complexity)]
fn send_and_read_head(
    method: &str,
    url: &Url,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    limits: &Limits,
) -> Result<(u16, Vec<(String, String)>, Conn, bool), (HttpError, bool)> {
    let unsent = |e| (e, false);
    if method.is_empty()
        || !method.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
        })
    {
        return Err(unsent(HttpError::BadUrl(format!("unusable method `{method}`"))));
    }
    // `path` and `host` are public fields: nothing that could end the request line or a header may reach the wire
    let plain = |s: &str| !s.bytes().any(|b| b <= 0x20 || b == 0x7f);
    if !url.path.starts_with('/') || !plain(&url.path) || !plain(&url.host) {
        return Err(unsent(HttpError::BadUrl("the path must start with '/', and the host and path must have no space or control character".into())));
    }
    // framing is the builder's: a caller's own length or transfer coding would make the request
    // two messages to a server that reads them differently
    if let Some(name) =
        headers.iter().map(|(k, _)| k.trim()).find(|k| k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("transfer-encoding"))
    {
        return Err(unsent(HttpError::BadUrl(format!("the `{name}` header is set by the request itself"))));
    }
    let mut req = format!("{method} {} HTTP/1.1\r\nHost: {}\r\n", url.path, url.host_header());
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        req.push_str(&format!("User-Agent: LightCraft/{}\r\n", env!("CARGO_PKG_VERSION")));
    }
    req.push_str("Accept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n");
    for (k, v) in headers {
        if v.chars().any(|c| c == '\r' || c == '\n') || k.chars().any(|c| c == '\r' || c == '\n' || c == ':') {
            return Err(unsent(HttpError::BadUrl("header with a line break".into())));
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        let len = u64::try_from(b.len()).map_err(|_| unsent(HttpError::BadUrl("request body is too large to send".into())))?;
        req.push_str(&format!("Content-Length: {len}\r\n"));
    }
    req.push_str("\r\n");
    let mut stream = Stream::connect(url, limits).map_err(unsent)?;
    stream.write_all(req.as_bytes(), limits).map_err(unsent)?;
    let sent = body.map_or(Ok(()), |body| stream.write_all(body, limits));
    let mut conn = Conn { stream, buf: Vec::new(), pos: 0 };
    let fully_sent = sent.is_ok();
    let (status, headers) = match sent {
        // the whole request is out: whatever goes wrong reading the answer (a TLS failure, a reset,
        // a stall), the server may have acted on it
        Ok(()) => read_final_head(&mut conn, limits).map_err(|e| (e, true))?,
        // the server may have answered (413 Payload Too Large…) and stopped reading before the
        // whole body went: its answer says more than the broken send. When none can be read (a
        // reset can drop it), the send's own error stands. A cancel is never read past.
        Err(HttpError::Cancelled) => return Err(unsent(HttpError::Cancelled)),
        Err(e) => match read_final_head(&mut conn, limits) {
            Ok(head) => head,
            // cancelled while waiting for that answer: a cancel, not a failed send
            Err(HttpError::Cancelled) => return Err(unsent(HttpError::Cancelled)),
            Err(_) => return Err(unsent(e)),
        },
    };
    Ok((status, headers, conn, fully_sent))
}

/// `GET` with extra headers and no request body.
pub fn get(url: &Url, headers: &[(&str, String)], limits: &Limits) -> Result<Response, HttpError> {
    request("GET", url, headers, None, limits)
}

/// Send `POST url` with extra `headers` (the caller names the `Content-Type`) and `body`, then
/// read the status line and headers. The body is sent with its `Content-Length`.
pub fn post(url: &Url, headers: &[(&str, String)], body: &[u8], limits: &Limits) -> Result<Response, HttpError> {
    post_checked(url, headers, body, limits).map_err(|e| e.error)
}

/// A failed [`post_checked`]: why, and whether the whole request, body included, had gone out
/// before it failed. Once it had, the server may have acted on it whatever the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostError {
    pub error: HttpError,
    pub sent: bool,
}

/// [`post`], also saying whether the request had been sent in full when it failed: an upload
/// that can't be repeated safely tells "never arrived" from "arrived, answer lost" with it.
pub fn post_checked(url: &Url, headers: &[(&str, String)], body: &[u8], limits: &Limits) -> Result<Response, PostError> {
    request_checked("POST", url, headers, Some(body), limits)
}

/// Read a whole body that is expected to be small (JSON), refusing it if it exceeds `max` bytes —
/// from the announced length when there is one, and from the bytes actually read otherwise.
pub fn read_all(resp: &mut Response, max: u64, limits: &Limits) -> Result<Vec<u8>, HttpError> {
    if resp.content_length().is_some_and(|n| n > max) {
        return Err(HttpError::Protocol("the response is larger than the limit".into()));
    }
    let mut out: Vec<u8> = Vec::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = resp.read(&mut buf, limits)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) as u64 > max {
            return Err(HttpError::Protocol("the response is larger than the limit".into()));
        }
        out.extend_from_slice(buf.get(..n).unwrap_or_default());
    }
}

/// The final status and its headers. A server may send interim 1xx responses (100 Continue, 103
/// Early Hints, …) before the final one: they are skipped, up to a bounded number and byte total.
/// `101 Switching Protocols` is final (nothing here upgrades).
fn read_final_head(conn: &mut Conn, limits: &Limits) -> Result<(u16, Vec<(String, String)>), HttpError> {
    let mut interim = 0;
    let mut interim_bytes = 0usize;
    loop {
        let (status, headers, head_bytes) = read_head(conn, limits)?;
        if status == 101 || !(100..200).contains(&status) {
            return Ok((status, headers));
        }
        interim += 1;
        interim_bytes = interim_bytes.saturating_add(head_bytes);
        if interim > MAX_INTERIM || interim_bytes > MAX_INTERIM_BYTES {
            return Err(HttpError::Protocol(format!("more than {MAX_INTERIM} interim (1xx) responses")));
        }
    }
}

#[cfg(test)]
mod tests_tls;

#[cfg(test)]
mod tests_connect {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    use std::str::FromStr;

    use ecdsa_sha2 as _;
    use p256::ecdsa::{DerSignature, SigningKey};
    use p256::elliptic_curve::Generate;
    use p256::pkcs8::EncodePrivateKey;
    use x509_cert::builder::profile::BuilderProfile;
    use x509_cert::builder::{Builder, CertificateBuilder};
    use x509_cert::certificate::TbsCertificate;
    use x509_cert::der::Encode;
    use x509_cert::der::asn1::Ia5String;
    use x509_cert::der::oid::ObjectIdentifier;
    use x509_cert::ext::Extension;
    use x509_cert::ext::pkix::name::GeneralName;
    use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, SubjectAltName};
    use x509_cert::name::Name;
    use x509_cert::serial_number::SerialNumber;
    use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
    use x509_cert::time::{Time, Validity};

    struct TestPki {
        ca: rustls::pki_types::CertificateDer<'static>,
        server: rustls::pki_types::CertificateDer<'static>,
        key: rustls::pki_types::PrivatePkcs8KeyDer<'static>,
    }

    /// A certificate profile issued by `issuer`; it carries only the extensions added by hand
    struct Plain {
        issuer: Name,
        subject: Name,
    }

    impl BuilderProfile for Plain {
        fn get_issuer(&self, _subject: &Name) -> Name {
            self.issuer.clone()
        }

        fn get_subject(&self) -> Name {
            self.subject.clone()
        }

        fn build_extensions(
            &self,
            _spk: SubjectPublicKeyInfoRef<'_>,
            _issuer_spk: SubjectPublicKeyInfoRef<'_>,
            _tbs: &TbsCertificate,
        ) -> x509_cert::builder::Result<Vec<Extension>> {
            Ok(Vec::new())
        }
    }

    fn test_pki() -> TestPki {
        let now = std::time::SystemTime::now();
        let validity =
            Validity::new(Time::try_from(now - Duration::from_secs(60)).unwrap(), Time::try_from(now + Duration::from_secs(3600)).unwrap());
        let ca_key = SigningKey::generate();
        let ca_name = Name::from_str("CN=LightCraft local test CA").unwrap();
        let ca_spki = SubjectPublicKeyInfoOwned::from_key(ca_key.verifying_key()).unwrap();
        let mut ca_builder =
            CertificateBuilder::new(Plain { issuer: ca_name.clone(), subject: ca_name.clone() }, SerialNumber::from(1u32), validity, ca_spki)
                .unwrap();
        ca_builder.add_extension((true, &BasicConstraints { ca: true, path_len_constraint: None })).unwrap();
        let ca = ca_builder.build::<_, DerSignature>(&ca_key).unwrap();

        let server_key = SigningKey::generate();
        let server_spki = SubjectPublicKeyInfoOwned::from_key(server_key.verifying_key()).unwrap();
        let mut server_builder = CertificateBuilder::new(
            Plain { issuer: ca_name.clone(), subject: Name::from_str("CN=localhost").unwrap() },
            SerialNumber::from(2u32),
            validity,
            server_spki,
        )
        .unwrap();
        server_builder.add_extension(&SubjectAltName(vec![GeneralName::DnsName(Ia5String::new("localhost").unwrap())])).unwrap();
        server_builder.add_extension(&ExtendedKeyUsage(vec![ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1")])).unwrap();
        let server = server_builder.build::<_, DerSignature>(&ca_key).unwrap();

        TestPki {
            ca: ca.to_der().unwrap().into(),
            server: server.to_der().unwrap().into(),
            key: server_key.to_pkcs8_der().unwrap().as_bytes().to_vec().into(),
        }
    }

    fn test_client_config(ca: rustls::pki_types::CertificateDer<'static>) -> Arc<rustls::ClientConfig> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca).unwrap();
        Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    fn test_server_config(
        cert: rustls::pki_types::CertificateDer<'static>,
        key: rustls::pki_types::PrivatePkcs8KeyDer<'static>,
    ) -> Arc<rustls::ServerConfig> {
        Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key.into())
                .unwrap(),
        )
    }

    #[test]
    fn certificate_failures_are_distinct_from_protocol_failures() {
        let cert = tls_error(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer));
        assert!(matches!(cert, HttpError::TlsCertificate(_)), "{cert:?}");
        let protocol = tls_error(rustls::Error::DecryptError);
        assert!(matches!(protocol, HttpError::Tls(_)), "{protocol:?}");
    }

    /// 100 Continue is interim: the caller sees the final response only.
    #[test]
    fn continue_then_final_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ =
                s.write_all(b"HTTP/1.1 100 Continue\r\nContent-Length: 5\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Final: yes\r\n\r\nhello");
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("x-final"), Some("yes"));
        assert_eq!(read_all(&mut resp, 16, &limits(&cancel)).unwrap(), b"hello");
        server.join().unwrap();
    }

    /// 103 Early Hints is interim: its headers do not leak into the final response.
    #[test]
    fn early_hints_then_final_response() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 103 Early Hints\r\nLink: </style.css>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Final: yes\r\n\r\nhello",
            );
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("link"), None, "an interim header leaked into the final response");
        assert_eq!(resp.header("x-final"), Some("yes"));
        assert_eq!(read_all(&mut resp, 16, &limits(&cancel)).unwrap(), b"hello");
        server.join().unwrap();
    }

    /// 101 switches protocols: it is the terminal answer, never an ordinary HTTP success, and
    /// there is no HTTP body after it.
    #[test]
    fn switching_protocols_is_terminal() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\nnot an HTTP body");
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.status, 101);
        assert_eq!(resp.header("upgrade"), Some("websocket"));
        assert_eq!(read_all(&mut resp, 64, &limits(&cancel)).unwrap(), b"");
        server.join().unwrap();
    }

    /// The skip is bounded: a server cannot keep a request alive with interim responses forever.
    #[test]
    fn too_many_interim_responses_are_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let mut head = String::new();
            for _ in 0..(MAX_INTERIM + 1) {
                head.push_str("HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n");
            }
            head.push_str("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            let _ = s.write_all(head.as_bytes());
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let r = get(&url, &[], &limits(&cancel));
        assert!(matches!(&r, Err(HttpError::Protocol(m)) if m.contains("interim")), "{:?}", r.err());
        server.join().unwrap();
    }

    /// The skip is bounded in bytes as well as count: two legal-sized interim heads together
    /// cannot make the client buffer without limit.
    #[test]
    fn interim_responses_have_a_total_byte_budget() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let link = "x".repeat(40_000);
            let mut head = String::new();
            for _ in 0..2 {
                head.push_str(&format!("HTTP/1.1 103 Early Hints\r\nLink: {link}\r\n\r\n"));
            }
            head.push_str("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            let _ = s.write_all(head.as_bytes());
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let r = get(&url, &[], &limits(&cancel));
        assert!(matches!(&r, Err(HttpError::Protocol(m)) if m.contains("interim")), "{:?}", r.err());
        server.join().unwrap();
    }

    /// Framing headers belong to the request builder: a caller cannot smuggle a second length or
    /// transfer coding, and the refusal happens before any connection is attempted.
    #[test]
    fn caller_supplied_framing_headers_are_refused_before_connecting() {
        let cancel = AtomicBool::new(false);
        let limits = Limits { connect: Duration::from_millis(200), stall: Duration::from_millis(200), cancel: &cancel, deadline: None };
        for name in ["Content-Length", "content-length", "CONTENT-LENGTH", "Transfer-Encoding", "transfer-encoding"] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = Url::parse(&format!("http://{}/upload", listener.local_addr().unwrap())).unwrap();
            let r = request("POST", &url, &[(name, "1".into())], Some(b"x"), &limits);
            assert!(matches!(&r, Err(HttpError::BadUrl(_))), "{name}: {:?}", r.err());
            assert!(matches!(listener.accept(), Err(ref e) if e.kind() == ErrorKind::WouldBlock), "{name}: a connection was attempted");
        }
    }

    /// A request body larger than rustls's output buffer is sent in full: after every partial
    /// plaintext write, `write_all` drains the TLS records to the socket.
    #[test]
    fn a_tls_request_body_larger_than_the_rustls_buffer_is_sent_in_full() {
        const BODY_LEN: usize = 256 * 1024;
        let body: Vec<u8> = (0..BODY_LEN).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let pki = test_pki();
        let server_config = test_server_config(pki.server, pki.key);
        let client_config = test_client_config(pki.ca);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (received_tx, received_rx) = mpsc::channel();
        // the server says it has read the body, so the client keeps its socket open until then:
        // closing it with bytes still in flight resets the connection instead (Linux)
        let (kept_tx, kept_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut conn = rustls::ServerConnection::new(server_config).unwrap();
            while conn.is_handshaking() {
                conn.complete_io(&mut sock).unwrap();
            }
            sock.set_read_timeout(Some(TICK)).unwrap();
            while conn.wants_write() {
                conn.write_tls(&mut sock).unwrap();
            }

            let deadline = Instant::now() + Duration::from_secs(5);
            let mut received = Vec::with_capacity(BODY_LEN);
            let mut buf = [0u8; 16 * 1024];
            while received.len() < BODY_LEN && Instant::now() < deadline {
                while conn.wants_write() {
                    conn.write_tls(&mut sock).unwrap();
                }
                match conn.reader().read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        received.extend_from_slice(&buf[..n]);
                        continue;
                    }
                    Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => panic!("TLS server plaintext read: {e}"),
                }
                match conn.read_tls(&mut sock) {
                    Ok(0) => break,
                    Ok(_) => {
                        conn.process_new_packets().unwrap();
                    }
                    Err(e) if is_timeout(&e) => {}
                    Err(e) => panic!("TLS server socket read: {e}"),
                }
            }
            received_tx.send(received).unwrap();
            let _ = kept_tx.send(());
        });

        let (result_tx, result_rx) = mpsc::channel();
        let client_body = body.clone();
        let client = std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let limits = Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel, deadline: None };
            let name = rustls::pki_types::ServerName::try_from("localhost".to_string()).unwrap();
            let mut conn = rustls::ClientConnection::new(client_config, name).unwrap();
            // Make the regression independent of rustls's current default buffer size.
            conn.set_buffer_limit(Some(16 * 1024));
            let sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
            sock.set_read_timeout(Some(TICK)).unwrap();
            sock.set_write_timeout(Some(TICK)).unwrap();
            let mut stream = Stream::Tls(Box::new(conn), sock);
            stream.handshake(&limits).unwrap();
            let result = stream.write_all(&client_body, &limits);
            result_tx.send(result).unwrap();
            let _ = kept_rx.recv_timeout(Duration::from_secs(10));
        });

        let result = result_rx.recv_timeout(Duration::from_secs(10));
        let received = received_rx.recv_timeout(Duration::from_secs(10));
        server.join().unwrap();
        client.join().unwrap();
        result.expect("the TLS client did not finish").unwrap();
        let received = received.expect("the TLS server did not finish");
        assert_eq!(received.len(), BODY_LEN, "the server received only part of the request body");
        assert!(received == body, "the server received different request-body bytes");
    }

    /// A HEAD answer has no body even when it announces a length: reading it must not consume the
    /// bytes a server sends after the headers.
    #[test]
    fn a_head_response_never_reads_a_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = request("HEAD", &url, &[], None, &limits(&cancel)).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("content-length"), Some("5"), "the metadata is still visible");
        assert_eq!(read_all(&mut resp, 16, &limits(&cancel)).unwrap(), b"");
        server.join().unwrap();
    }

    /// Ordinary caller headers still go out as given, and the builder adds the framing once.
    #[test]
    fn valid_caller_headers_keep_builder_framing() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut text = String::new();
            let mut buf = [0u8; 1024];
            while !text.contains("\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                text.push_str(&String::from_utf8_lossy(buf.get(..n).unwrap_or_default()));
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            text
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/upload")).unwrap();
        let headers = [("Content-Type", "text/plain".to_string()), ("X-Test", "yes".to_string())];
        let mut resp = request("POST", &url, &headers, Some(b"hi"), &limits(&cancel)).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(read_all(&mut resp, 16, &limits(&cancel)).unwrap(), b"ok");
        let text = server.join().unwrap();
        let lower = text.to_ascii_lowercase();
        assert_eq!(lower.matches("content-length:").count(), 1, "{text}");
        assert!(lower.contains("content-length: 2\r\n"), "{text}");
        assert!(!lower.contains("transfer-encoding:"), "{text}");
        assert!(lower.contains("content-type: text/plain\r\n"), "{text}");
        assert!(lower.contains("x-test: yes\r\n"), "{text}");
    }

    /// A chunked body has no announced length, so the limit is enforced as the chunks arrive.
    #[test]
    fn a_chunked_body_over_the_read_limit_is_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n1\r\n!\r\n0\r\n\r\n");
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.content_length(), None);
        let r = read_all(&mut resp, 5, &limits(&cancel));
        assert!(matches!(r, Err(HttpError::Protocol(ref m)) if m.contains("larger than the limit")), "{r:?}");
        server.join().unwrap();
    }

    /// The cap is enforced as bytes arrive: a chunk that announces far more than the cap is
    /// refused as soon as the cap is passed, without waiting for the announced chunk.
    #[test]
    fn read_all_stops_at_the_cap_before_a_huge_chunk_arrives() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let _ = s.write_all(b"800000\r\n"); // 8 MiB announced, only 4 KiB sent
            let _ = s.write_all(&[b'x'; 4096]);
            std::thread::sleep(Duration::from_millis(500));
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.content_length(), None);
        let t = Instant::now();
        let r = read_all(&mut resp, 1000, &limits(&cancel));
        assert!(matches!(r, Err(HttpError::Protocol(ref m)) if m.contains("larger than the limit")), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "waited for the announced chunk: {:?}", t.elapsed());
        drop(server);
    }

    /// A chunk larger than the caller's buffer is handed over in buffer-sized pieces: the
    /// response reader never buffers the whole chunk for the caller.
    #[test]
    fn a_large_chunk_is_read_in_bounded_pieces() {
        const BODY: usize = 256 * 1024;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let _ = s.write_all(format!("{BODY:x}\r\n").as_bytes());
            let _ = s.write_all(&vec![b'x'; BODY]);
            let _ = s.write_all(b"\r\n0\r\n\r\n");
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/f")).unwrap();
        let mut resp = get(&url, &[], &limits(&cancel)).unwrap();
        assert_eq!(resp.content_length(), None);
        let mut buf = [0u8; 1024];
        let mut total = 0;
        loop {
            let n = resp.read(&mut buf, &limits(&cancel)).unwrap();
            if n == 0 {
                break;
            }
            assert!(n <= buf.len(), "a read returned more than the caller's buffer: {n}");
            total += n;
        }
        assert_eq!(total, BODY);
        server.join().unwrap();
    }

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

    #[test]
    fn a_plain_read_that_returns_after_cancel_reports_cancelled() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap();
            go_rx.recv().unwrap();
            sock.write_all(b"hello").unwrap();
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let limits = Limits { connect: Duration::from_secs(2), stall: Duration::from_secs(2), cancel: &cancel, deadline: None };
        let url = Url::parse(&format!("http://{addr}/")).unwrap();
        let mut resp = request("GET", &url, &[], None, &limits).unwrap();
        let canceller_cancel = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            canceller_cancel.store(true, Ordering::SeqCst);
            let _ = go_tx.send(());
        });
        let mut buf = [0u8; 16];
        assert_eq!(resp.read(&mut buf, &limits), Err(HttpError::Cancelled));
        canceller.join().unwrap();
        server.join().unwrap();
    }

    /// One request read whole by a local server (head up to the blank line, then
    /// `Content-Length` bytes of body), answered with `reply`.
    fn serve_once(reply: &'static str) -> (String, std::thread::JoinHandle<(String, Vec<u8>)>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&got[..head_end]).to_string();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map(|v| v.trim().parse().unwrap()).unwrap_or(0);
            while got.len() < head_end + len {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            s.write_all(reply.as_bytes()).unwrap();
            (head, got[head_end..].to_vec())
        });
        (addr, h)
    }

    #[test]
    fn posts_a_body_with_its_length_and_reads_the_answer() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello world");
        let cancel = AtomicBool::new(false);
        let limits = Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel, deadline: None };
        let body = vec![7u8; 200_000];
        let url = Url::parse(&format!("{addr}/upload")).unwrap();
        let mut r = post(&url, &[("Content-Type", "application/octet-stream".into())], &body, &limits).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.read_to_end(1024, &limits).unwrap(), b"hello world");
        let (head, got) = server.join().unwrap();
        assert!(head.starts_with("POST /upload HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("Content-Length: 200000\r\n") && head.contains("Content-Type: application/octet-stream\r\n"), "{head}");
        assert_eq!(got, body);
    }

    #[test]
    fn interim_answers_are_skipped_up_to_a_limit() {
        let (addr, server) =
            serve_once("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let cancel = AtomicBool::new(false);
        let limits = Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel, deadline: None };
        let url = Url::parse(&format!("{addr}/upload")).unwrap();
        let mut r = post(&url, &[], b"x", &limits).unwrap();
        assert_eq!(r.status, 200, "the final status, not the interim ones");
        assert_eq!(r.read_to_end(16, &limits).unwrap(), b"ok");
        server.join().unwrap();

        let endless = "HTTP/1.1 100 Continue\r\n\r\n".repeat(MAX_INTERIM + 1);
        let (addr, server) = serve_once(Box::leak(endless.into_boxed_str()));
        let url = Url::parse(&format!("{addr}/upload")).unwrap();
        assert!(matches!(post(&url, &[], b"x", &limits), Err(HttpError::Protocol(_))), "a server that never answers is refused");
        server.join().unwrap();
    }

    /// A server that answers `reply` as soon as it has the head, then reads no further (holding
    /// the connection until the client has its answer); the client's answer to a large POST.
    fn refused_while_sending(reply: &'static [u8]) -> Result<Response, HttpError> {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
            }
            s.write_all(reply).unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(30));
        });
        let cancel = AtomicBool::new(false);
        let limits = Limits { connect: Duration::from_secs(5), stall: Duration::from_millis(500), cancel: &cancel, deadline: None };
        // far more than the socket buffers hold: the send stalls once the server stops reading
        let body = vec![0u8; 64 * 1024 * 1024];
        let url = Url::parse(&format!("{addr}/upload")).unwrap();
        let r = post(&url, &[], &body, &limits).map(|mut r| {
            let _ = r.read_to_end(64, &limits);
            r
        });
        let _ = done_tx.send(());
        server.join().unwrap();
        r
    }

    #[test]
    fn a_refusal_sent_while_the_body_was_going_is_the_answer() {
        let r = refused_while_sending(b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 8\r\n\r\ntoo big!");
        assert_eq!(r.expect("the server's answer, not the stalled send").status, 413);
        // any final status is the answer: a refused sign-in reaches the caller as one
        let r = refused_while_sending(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(r.expect("the server's answer").status, 401);
    }

    #[test]
    fn read_to_end_refuses_an_answer_over_its_cap() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello world");
        let cancel = AtomicBool::new(false);
        let limits = Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel, deadline: None };
        let mut r = get(&Url::parse(&addr).unwrap(), &[], &limits).unwrap();
        assert!(matches!(r.read_to_end(4, &limits), Err(HttpError::Protocol(_))));
        server.join().unwrap();
    }
}

#[cfg(test)]
mod tests_post_checked {
    use std::net::TcpListener;

    use super::*;

    fn limits(cancel: &AtomicBool) -> Limits<'_> {
        Limits { connect: Duration::from_secs(2), stall: Duration::from_secs(2), cancel, deadline: None }
    }

    /// The whole request went out, then the connection broke before any answer: the server may
    /// have acted on it, and the error says the request was sent.
    #[test]
    fn a_break_after_the_whole_request_says_it_was_sent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = vec![b'x'; 4096];
        let n = body.len();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // read the head and the whole body, then hang up without a word
            let mut got = Vec::new();
            let mut buf = [0u8; 1024];
            while !got.windows(4).position(|w| w == b"\r\n\r\n").is_some_and(|i| got.len() >= i + 4 + n) {
                let k = s.read(&mut buf).unwrap();
                if k == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..k]);
            }
        });
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/up")).unwrap();
        let e = post_checked(&url, &[("Content-Type", "application/octet-stream".into())], &body, &limits(&cancel)).err().unwrap();
        server.join().unwrap();
        assert!(e.sent, "the request was out before the answer failed: {e:?}");
    }

    /// Nothing listening: the request never went, and the error says so.
    #[test]
    fn a_refused_connection_was_never_sent() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let cancel = AtomicBool::new(false);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/up")).unwrap();
        let e = post_checked(&url, &[("Content-Type", "application/octet-stream".into())], b"x", &limits(&cancel)).err().unwrap();
        assert!(!e.sent && matches!(e.error, HttpError::Connect(_)), "{e:?}");
    }
}
