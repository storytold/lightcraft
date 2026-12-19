//! A small HTTP/1.1 client for model downloads and uploads, in pure Rust: `std::net` sockets and,
//! for `https://`, rustls with the RustCrypto provider (`rustls-rustcrypto`; no `ring` or
//! `aws-lc-rs`, so nothing is compiled from C or assembly) and the Mozilla root certificates
//! (`webpki-roots`).
//!
//! Only what a large-file download or a form upload needs: `GET` and `POST` with a body of known
//! length, one request per connection (`Connection: close`), `Range` requests for resuming,
//! redirects (followed by the caller), `Content-Length`, chunked and read-to-close bodies. Every
//! read and write waits at most `stall` for progress and checks the cancel flag at least twice a
//! second, so a dead server or a cancelled transfer never hangs the calling thread. No proxies
//! (see docs/ai-masks.md).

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
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }
}

/// How often a blocked read wakes up to check the cancel flag.
const TICK: Duration = Duration::from_millis(250);
/// Longest status line + headers accepted.
const MAX_HEAD: usize = 64 * 1024;
/// Most interim (1xx) responses read before the final one. A server sends one or two (100 Continue, 103 Early
/// Hints); one that keeps sending them would otherwise hold the request in its heads.
const MAX_INTERIM: usize = 16;
/// Request body bytes handed to TLS at a time.
const WRITE_PIECE: usize = 64 * 1024;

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
                // buffered by rustls, then sent as TLS records; a piece at a time, so a large
                // upload is never held twice in memory and the cancel flag is checked as it goes
                for piece in data.chunks(WRITE_PIECE) {
                    conn.writer().write_all(piece).map_err(|e| HttpError::Tls(e.to_string()))?;
                    while conn.wants_write() {
                        Self::retry(limits, || conn.write_tls(sock))?;
                    }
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

/// Send `GET url` with extra `headers` and read the status line and headers. A `User-Agent` among
/// `headers` replaces the default `LightCraft/<version>` (it is sent once either way: the OSM tile
/// policy asks for one distinct User-Agent).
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

fn request(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, limits: &Limits) -> Result<Response, HttpError> {
    request_checked(method, url, headers, body, limits).map_err(|e| e.error)
}

fn request_checked(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, limits: &Limits) -> Result<Response, PostError> {
    let (status, headers, conn, sent) = send_and_read_head(method, url, headers, body, limits).map_err(|(error, sent)| PostError { error, sent })?;
    let find = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let body = if status == 204 || status == 304 || (100..200).contains(&status) {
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
    // `path` and `host` are public fields: nothing that could end the request line or a header may reach the wire
    let plain = |s: &str| !s.bytes().any(|b| b <= 0x20 || b == 0x7f);
    if !url.path.starts_with('/') || !plain(&url.path) || !plain(&url.host) {
        return Err(unsent(HttpError::BadUrl("the path must start with '/', and the host and path must have no space or control character".into())));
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
    if let Some(body) = body {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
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

/// The final status and its headers. Interim answers (`100 Continue`, `103 Early Hints`) come
/// before it and are skipped, a bounded number of times; `101 Switching Protocols` is final
/// (nothing here upgrades).
fn read_final_head(conn: &mut Conn, limits: &Limits) -> Result<(u16, Vec<(String, String)>), HttpError> {
    for _ in 0..=MAX_INTERIM {
        let (status, headers) = read_head(conn, limits)?;
        if !(100..200).contains(&status) || status == 101 {
            return Ok((status, headers));
        }
    }
    Err(HttpError::Protocol(format!("more than {MAX_INTERIM} interim (1xx) responses")))
}

/// One status line and its headers.
fn read_head(conn: &mut Conn, limits: &Limits) -> Result<(u16, Vec<(String, String)>), HttpError> {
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
    Ok((status, headers))
}

#[cfg(test)]
mod tests_connect {
    use super::*;

    fn limits(cancel: &AtomicBool) -> Limits<'_> {
        Limits { connect: Duration::from_millis(300), stall: Duration::from_secs(1), cancel, deadline: None }
    }

    /// A server that trickles bytes (one per 100 ms, never stalling a full second) is stopped at the
    /// request's deadline instead of holding it for as long as it likes.
    #[test]
    fn a_trickling_server_is_stopped_at_the_deadline() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(
                b"HTTP/1.1 200 OK
",
            );
            for _ in 0..100 {
                if s.write_all(b"X").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let cancel = AtomicBool::new(false);
        let limits = Limits { deadline: Some(Instant::now() + Duration::from_millis(500)), ..limits(&cancel) };
        let url = Url::parse(&format!("http://127.0.0.1:{port}/t")).unwrap();
        let t = Instant::now();
        let r = get(&url, &[], &limits);
        assert!(matches!(r, Err(HttpError::TooSlow)), "{:?}", r.err());
        assert!(t.elapsed() < Duration::from_secs(3), "stopped near the deadline: {:?}", t.elapsed());
        drop(server);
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
            let r = get(&url, &[], &limits(&cancel)).map(|r| r.status);
            let _ = server.join();
            r
        };
        assert_eq!(serve(2).unwrap(), 200, "a couple of Early Hints, then the response");
        let r = serve(10_000);
        assert!(matches!(&r, Err(HttpError::Protocol(m)) if m.contains("interim")), "{r:?}");
    }

    /// A name lookup that hangs is given up on at the connect timeout, and Cancel stops it at once (issue #1532).
    #[test]
    fn a_hung_name_lookup_times_out_and_can_be_cancelled() {
        let cancel = AtomicBool::new(false);
        let slow = || {
            std::thread::sleep(Duration::from_secs(10));
            Ok(Vec::new())
        };
        let t = Instant::now();
        let r = lookup("slow.example", slow, Instant::now() + Duration::from_millis(300), &limits(&cancel));
        assert!(matches!(&r, Err(HttpError::Connect(m)) if m.contains("timed out")), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // Cancel while the lookup is waiting on the resolver, not before it starts
        let t = Instant::now();
        let r = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Relaxed);
            });
            lookup("slow.example", slow, Instant::now() + Duration::from_secs(30), &limits(&cancel))
        });
        assert!(matches!(r, Err(HttpError::Cancelled)), "{r:?}");
        assert!(t.elapsed() >= Duration::from_millis(100) && t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        // and a lookup asked for after Cancel doesn't start
        assert!(matches!(lookup("slow.example", slow, Instant::now() + Duration::from_secs(30), &limits(&cancel)), Err(HttpError::Cancelled)));
        // a lookup that answers is used
        let cancel = AtomicBool::new(false);
        let local: SocketAddr = "127.0.0.1:9".parse().unwrap();
        assert_eq!(lookup("local", move || Ok(vec![local]), Instant::now() + Duration::from_secs(5), &limits(&cancel)).unwrap(), [local]);
    }

    /// Several addresses that don't answer share one deadline instead of each getting the full timeout.
    #[test]
    fn addresses_share_one_connect_deadline() {
        let cancel = AtomicBool::new(false);
        // non-routable addresses: each either hangs until the deadline or fails at once, never longer
        let addrs: Vec<SocketAddr> = (1..=5).map(|i| format!("10.255.255.{i}:81").parse().unwrap()).collect();
        let t = Instant::now();
        let r = connect_any("blackhole", &addrs, Instant::now() + Duration::from_millis(400), &limits(&cancel));
        assert!(r.is_err());
        assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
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
            match get(&url, &[], &limits(&cancel)) {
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
