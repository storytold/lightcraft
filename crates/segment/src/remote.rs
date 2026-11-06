//! Private SAM 3 transport. Bind the worker to loopback and forward it over SSH, or set a shared
//! [`TOKEN_ENV`] on both ends to reach it over a network you trust.
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use crate::{Click, Encoded, INPUT, MASK_SIDE, Sam3};
use serde::{Deserialize, Serialize};

const CONTROL_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(9 * 60);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
pub const ENV: &str = "LIGHTCRAFT_SAM3_REMOTE";
/// The secret both ends share. Without it they stay on loopback.
pub const TOKEN_ENV: &str = "LIGHTCRAFT_SAM3_TOKEN";
/// Shortest [`TOKEN_ENV`] the worker takes: it is all that guards the port.
const TOKEN_MIN: usize = 16;
/// How long a new connection has to present the token, so that a silent one doesn't hold the
/// worker, which serves one client at a time.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
pub enum Operation {
    Prepare,
    Clicks(Vec<[f32; 3]>),
    Text(String),
    /// The photo's subject among its people and animals ([`Sam3::segment_subject`]), from where
    /// the camera focused (normalized `[x, y]`) when the file records it.
    Subject(Option<[f32; 2]>),
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub width: usize,
    pub height: usize,
    pub temporary: bool,
    pub operation: Operation,
}

impl Request {
    pub fn validate(&self) -> Result<(), String> {
        if self.width > INPUT || self.height > INPUT || (self.width == 0) != (self.height == 0) {
            return Err("invalid SAM image dimensions".into());
        }
        if self.temporary && self.width == 0 {
            return Err("detail pass requires an image".into());
        }
        match &self.operation {
            Operation::Prepare | Operation::Subject(None) => {}
            Operation::Subject(Some(f)) if f.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) => {}
            Operation::Text(text) if text.len() <= 4096 && text.split([',', ';']).any(|p| !p.trim().is_empty()) => {}
            Operation::Clicks(clicks)
                if !clicks.is_empty()
                    && clicks.len() <= 64
                    && clicks.iter().all(|c| {
                        c.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&c[0]) && (0.0..=1.0).contains(&c[1]) && (c[2] == 0.0 || c[2] == 1.0)
                    })
                    && clicks.iter().any(|c| c[2] == 1.0) => {}
            _ => return Err("invalid SAM prompt".into()),
        }
        Ok(())
    }
}

pub fn configured() -> Option<String> {
    std::env::var(ENV).ok().filter(|v| !v.trim().is_empty())
}

/// The shared secret in the environment, if any.
pub fn token() -> Option<String> {
    std::env::var(TOKEN_ENV).ok().filter(|v| !v.trim().is_empty())
}

pub fn read_frame(reader: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "SAM frame exceeds limit"));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    Ok(data)
}

fn write_frame(writer: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let size = u32::try_from(data.len()).map_err(io::Error::other)?;
    writer.write_all(&size.to_be_bytes())?;
    writer.write_all(data)
}

pub struct Client {
    stream: TcpStream,
    pub key: Option<u64>,
}

impl Client {
    pub fn connect(endpoint: &str) -> Result<Self, String> {
        Self::connect_with(endpoint, token().as_deref())
    }

    fn connect_with(endpoint: &str, token: Option<&str>) -> Result<Self, String> {
        let addresses: Vec<SocketAddr> = endpoint.to_socket_addrs().map_err(|e| format!("SAM endpoint must be a host:port: {e}"))?.collect();
        if token.is_none() && addresses.iter().any(|a| !a.ip().is_loopback()) {
            return Err(format!("SAM endpoint off this machine needs {TOKEN_ENV}; or use an SSH tunnel for remote access"));
        }
        let mut last = format!("SAM endpoint {endpoint} has no address");
        for address in addresses {
            match TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
                Ok(mut stream) => {
                    stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
                    stream.set_write_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
                    if let Some(token) = token {
                        say_hello(&mut stream, token)?;
                    }
                    return Ok(Self { stream, key: None });
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(last)
    }

    pub fn request(&mut self, request: &Request, rgb: &[u8]) -> Result<Option<Vec<f32>>, String> {
        request.validate()?;
        if rgb.len() != request.width * request.height * 3 {
            return Err("SAM RGB buffer size does not match dimensions".into());
        }
        let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        write_frame(&mut self.stream, &bytes).map_err(|e| e.to_string())?;
        write_frame(&mut self.stream, rgb).map_err(|e| e.to_string())?;
        let response = read_frame(&mut self.stream, RESPONSE_LIMIT).map_err(|e| e.to_string())?;
        let result: Result<Option<Vec<f32>>, String> = serde_json::from_slice(&response).map_err(|e| e.to_string())?;
        let logits = result?;
        if logits.as_ref().is_some_and(|v| v.len() != MASK_SIDE * MASK_SIDE || v.iter().any(|n| !n.is_finite())) {
            return Err("invalid SAM mask response".into());
        }
        Ok(logits)
    }
}

/// The client's half of the handshake: the token, then the worker's verdict.
fn say_hello(stream: &mut (impl Read + Write), token: &str) -> Result<(), String> {
    write_frame(stream, token.as_bytes()).map_err(|e| e.to_string())?;
    let verdict = read_frame(stream, CONTROL_LIMIT).map_err(|e| format!("SAM worker closed the connection: {e}"))?;
    serde_json::from_slice::<Result<(), String>>(&verdict).map_err(|e| e.to_string())?
}

/// The worker's half of the handshake. The client hears why it was turned away.
fn check_hello(stream: &mut (impl Read + Write), token: &str) -> Result<(), String> {
    let hello = read_frame(stream, CONTROL_LIMIT).map_err(|e| e.to_string())?;
    let verdict = if same_token(&hello, token.as_bytes()) { Ok(()) } else { Err("SAM worker refused the token".to_string()) };
    write_frame(stream, &serde_json::to_vec(&verdict).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    verdict
}

/// Compares every byte, so the time taken doesn't tell how much of a guess was right.
fn same_token(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |difference, (x, y)| difference | (x ^ y)) == 0
}

pub fn text_logits(model: &mut Sam3, enc: &mut Encoded, text: &str) -> crate::Result<Option<Vec<f32>>> {
    let mut merged: Option<Vec<f32>> = None;
    for phrase in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(p) = model.segment_text(enc, phrase, 0.5)? {
            if let Some(m) = &mut merged {
                for (a, b) in m.iter_mut().zip(p.logits) {
                    *a = a.max(b);
                }
            } else {
                merged = Some(p.logits);
            }
        }
    }
    Ok(merged)
}

fn predict(model: &mut Sam3, enc: &mut Encoded, operation: Operation) -> Result<Option<Vec<f32>>, String> {
    match operation {
        Operation::Prepare => {
            model.prepare_clicks(enc).map_err(|e| e.to_string())?;
            Ok(None)
        }
        Operation::Text(text) => text_logits(model, enc, &text).map_err(|e| e.to_string()),
        // (the reference score threshold, as a local Find Subject uses)
        Operation::Subject(focus) => {
            let p = model.segment_subject(enc, focus.map(|f| (f[0], f[1])), 0.5).map_err(|e| e.to_string())?;
            Ok(p.map(|p| p.logits))
        }
        Operation::Clicks(points) => {
            let clicks: Vec<_> = points.into_iter().map(|p| Click { x: p[0], y: p[1], positive: p[2] == 1.0 }).collect();
            Ok(Some(model.segment_clicks(enc, &clicks).map_err(|e| e.to_string())?.logits))
        }
    }
}

fn serve_client(stream: &mut TcpStream, dir: &Path, device: candle_core::Device, token: Option<&str>) -> Result<(), String> {
    stream.set_write_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
    if let Some(token) = token {
        stream.set_read_timeout(Some(HELLO_TIMEOUT)).map_err(|e| e.to_string())?;
        check_hello(stream, token)?;
    }
    stream.set_read_timeout(Some(Duration::from_secs(10 * 60))).map_err(|e| e.to_string())?;
    let mut model = None;
    let mut cache = None;
    loop {
        let frame = read_frame(stream, CONTROL_LIMIT).map_err(|e| e.to_string())?;
        let request: Request = serde_json::from_slice(&frame).map_err(|e| e.to_string())?;
        request.validate()?;
        let rgb = read_frame(stream, request.width * request.height * 3).map_err(|e| e.to_string())?;
        if rgb.len() != request.width * request.height * 3 {
            return Err("invalid RGB payload".into());
        }
        let started = std::time::Instant::now();
        let result = (|| {
            if model.is_none() {
                model = Some(Sam3::load_on(dir, device.clone()).map_err(|e| e.to_string())?);
            }
            let m = model.as_mut().ok_or("SAM model unavailable")?;
            let mut temporary = None;
            if request.width > 0 {
                let encoded = m.encode(&rgb, request.width, request.height).map_err(|e| e.to_string())?;
                if request.temporary {
                    temporary = Some(encoded);
                } else {
                    cache = Some(encoded);
                }
            }
            let enc = if request.temporary { temporary.as_mut() } else { cache.as_mut() }.ok_or("SAM image cache empty")?;
            predict(m, enc, request.operation)
        })();
        eprintln!(
            "SAM3 Metal request elapsed={:.3}s image={}x{} detail={} success={}",
            started.elapsed().as_secs_f64(),
            request.width,
            request.height,
            request.temporary,
            result.is_ok()
        );
        let response = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
        write_frame(stream, &response).map_err(|e| e.to_string())?;
        if result.is_err() {
            return Err("SAM inference failed; session released".into());
        }
    }
}

fn serve_connections<I, C, H, S>(incoming: I, mut handle_client: H, mut retry_sleep: S)
where
    I: IntoIterator<Item = io::Result<C>>,
    H: FnMut(&mut C) -> Result<(), String>,
    S: FnMut(Duration),
{
    for connection in incoming {
        let mut stream = match connection {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("SAM3 accept failed: {error}");
                retry_sleep(ACCEPT_RETRY_DELAY);
                continue;
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_client(&mut stream)));
        match result {
            Ok(Err(error)) => eprintln!("SAM3 session closed: {error}"),
            Err(_) => eprintln!("SAM3 session panicked; model released"),
            Ok(Ok(())) => {}
        }
    }
}

/// Why a worker may not listen like this, if it may not: off loopback it needs a real token.
fn listen_error(address: SocketAddr, token: Option<&str>) -> Option<String> {
    match token {
        Some(t) if t.len() < TOKEN_MIN => Some(format!("{TOKEN_ENV} must have at least {TOKEN_MIN} characters")),
        None if !address.ip().is_loopback() => Some(format!("SAM worker off loopback requires {TOKEN_ENV}")),
        _ => None,
    }
}

pub fn serve(address: SocketAddr, dir: &Path, device: candle_core::Device, token: Option<&str>) -> Result<(), String> {
    if let Some(error) = listen_error(address, token) {
        return Err(error);
    }
    if !device.is_metal() {
        return Err("SAM worker requires a Metal device".into());
    }
    if !crate::is_model_dir(dir) {
        return Err("SAM model files are missing".into());
    }
    let listener = TcpListener::bind(address).map_err(|e| e.to_string())?;
    eprintln!("SAM3 worker listening on {address}; device=Metal; idle unload=600s");
    serve_connections(listener.incoming(), |stream| serve_client(stream, dir, device.clone(), token), std::thread::sleep);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const TOKEN: &str = "0123456789abcdef";

    fn worker(token: &'static str) -> (SocketAddr, thread::JoinHandle<Result<(), String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || check_hello(&mut listener.accept().unwrap().0, token));
        (address, handle)
    }

    #[test]
    fn the_right_token_is_let_in() {
        let (address, worker) = worker(TOKEN);
        assert!(Client::connect_with(&address.to_string(), Some(TOKEN)).is_ok());
        assert!(worker.join().unwrap().is_ok());
    }

    #[test]
    fn a_wrong_token_is_told_and_refused() {
        let (address, worker) = worker(TOKEN);
        let error = Client::connect_with(&address.to_string(), Some("fedcba9876543210")).err().unwrap();
        assert!(error.contains("refused the token"), "{error}");
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn a_host_name_resolves() {
        let (address, worker) = worker(TOKEN);
        assert!(Client::connect_with(&format!("localhost:{}", address.port()), Some(TOKEN)).is_ok());
        assert!(worker.join().unwrap().is_ok());
    }

    #[test]
    fn a_client_without_a_token_stays_on_loopback() {
        let error = Client::connect_with("192.0.2.1:8793", None).err().unwrap();
        assert!(error.contains(TOKEN_ENV), "{error}");
    }

    #[test]
    fn a_worker_without_a_token_stays_on_loopback() {
        assert!(listen_error("0.0.0.0:8793".parse().unwrap(), None).is_some());
        assert!(listen_error("127.0.0.1:8793".parse().unwrap(), None).is_none());
        assert!(listen_error("0.0.0.0:8793".parse().unwrap(), Some(TOKEN)).is_none());
    }

    #[test]
    fn a_short_token_is_refused_everywhere() {
        assert!(listen_error("127.0.0.1:8793".parse().unwrap(), Some("short")).is_some());
    }

    #[test]
    fn tokens_compare_whole() {
        assert!(same_token(b"abc", b"abc"));
        assert!(!same_token(b"abc", b"abd"));
        assert!(!same_token(b"abc", b"abcd"));
    }

    fn accept_error<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::ConnectionAborted, "injected accept failure"))
    }

    #[test]
    fn sam_accept_error_before_client_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [accept_error(), Ok(1_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1]);
    }

    #[test]
    fn sam_accept_error_between_clients_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [Ok(1_u8), accept_error(), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1, 2]);
    }

    #[test]
    fn sam_accept_repeated_errors_back_off() {
        let mut handled = Vec::new();
        let mut delays = Vec::new();
        serve_connections(
            [accept_error(), accept_error(), Ok(1_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |delay| delays.push(delay),
        );

        assert_eq!(handled, [1]);
        assert_eq!(delays, [Duration::from_millis(100), Duration::from_millis(100)]);
    }

    #[test]
    fn sam_accept_client_failure_keeps_serving() {
        let mut handled = Vec::new();
        let mut delays = Vec::new();
        serve_connections(
            [Ok(1_u8), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                if *stream == 1 { Err("injected client failure".into()) } else { Ok(()) }
            },
            |delay| delays.push(delay),
        );

        assert_eq!(handled, [1, 2]);
        assert!(delays.is_empty());
    }

    #[test]
    fn sam_accept_client_panic_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [Ok(1_u8), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                if *stream == 1 {
                    std::panic::resume_unwind(Box::new("injected client panic"));
                }
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1, 2]);
    }
}
