use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Error, Result};

const TIMEOUT: Duration = Duration::from_secs(300);
/// Browsers send every cookie for 127.0.0.1, also those of other local servers.
const REQUEST_LIMIT: usize = 64 * 1024;

/// What the browser shows after the person answers, in the app's language.
#[derive(Clone, Debug)]
pub struct AnswerPage {
    pub received: String,
    pub refused: String,
    pub unknown: String,
}

impl Default for AnswerPage {
    fn default() -> Self {
        Self {
            received: "Storage Craft has your answer. Return to the app to finish.".into(),
            refused: "The connection was not made. You can close this page.".into(),
            unknown: "This is not a Storage Craft answer.".into(),
        }
    }
}

/// What the consent page asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intent {
    /// The app's own Storage Craft folder.
    Workspace,
    /// The app's folder, plus files the person chooses on the page. Needs a
    /// server with versioning.
    ChooseFiles,
}

/// A consent page waiting for its answer on a loopback listener.
pub struct Connect {
    listener: TcpListener,
    pub url: Url,
    redirect: String,
    path: String,
    authority: String,
    state: String,
    verifier: String,
    page: AnswerPage,
}

pub(crate) struct Approved {
    pub(crate) code: String,
    pub(crate) redirect: String,
    pub(crate) verifier: String,
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

fn handle() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Protocol("no secure random numbers"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn is_handle(value: &str) -> bool {
    value.len() == 43 && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl Connect {
    pub(crate) fn begin(origin: &Url, app: &str, path: &str, page: AnswerPage, intent: Intent) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let authority = listener.local_addr()?.to_string();
        let redirect = format!("http://{authority}{path}");
        let (state, verifier) = (handle()?, handle()?);
        let mut url = origin.clone();
        url.set_path("/connect");
        url.query_pairs_mut()
            .append_pair("app", app)
            .append_pair("redirect", &redirect)
            .append_pair("state", &state)
            .append_pair("challenge", &hash(verifier.as_bytes()));
        if intent == Intent::ChooseFiles {
            url.query_pairs_mut().append_pair("intent", "edit");
        }
        Ok(Self { listener, url, redirect, path: path.into(), authority, state, verifier, page })
    }

    /// Waits for the browser. Requests that are not this answer are ignored.
    pub(crate) fn wait(self, stop: &AtomicBool) -> Result<Approved> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((socket, _)) => match self.answer(socket) {
                    Some(Ok(code)) => return Ok(Approved { code, redirect: self.redirect, verifier: self.verifier }),
                    Some(Err(error)) => return Err(error),
                    None => {}
                },
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::Cancelled)
    }

    fn answer(&self, mut socket: TcpStream) -> Option<Result<String>> {
        socket.set_nonblocking(false).ok()?;
        socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        socket.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        let started = Instant::now();
        while !request.windows(4).any(|end| end == b"\r\n\r\n") {
            let count = socket.read(&mut chunk).ok()?;
            if count == 0 || request.len() + count > REQUEST_LIMIT || started.elapsed() > Duration::from_secs(5) {
                return None;
            }
            request.extend_from_slice(&chunk[..count]);
        }
        let decision = std::str::from_utf8(&request).ok().and_then(|text| self.parse(text));
        let (status, message) = match &decision {
            Some(Ok(_)) => ("200 OK", &self.page.received),
            Some(Err(_)) => ("200 OK", &self.page.refused),
            None => ("400 Bad Request", &self.page.unknown),
        };
        let _ = write!(
            socket,
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{message}",
            message.len()
        );
        decision
    }

    fn parse(&self, request: &str) -> Option<Result<String>> {
        let mut lines = request.split("\r\n");
        let target = lines.next()?.strip_prefix("GET ")?.strip_suffix(" HTTP/1.1")?;
        let mut hosts = lines.filter_map(|line| line.split_once(':')).filter(|(name, _)| name.eq_ignore_ascii_case("host"));
        if hosts.next()?.1.trim() != self.authority || hosts.next().is_some() {
            return None;
        }
        let (path, query) = target.split_once('?')?;
        if path != self.path {
            return None;
        }
        let (mut state, mut code, mut error) = (None, None, None);
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let slot = match key.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut error,
                _ => continue,
            };
            if slot.replace(value.into_owned()).is_some() {
                return None;
            }
        }
        // Compare digests so timing says nothing about the expected state.
        if hash(state?.as_bytes()) != hash(self.state.as_bytes()) {
            return None;
        }
        match (code, error.as_deref()) {
            (None, Some("access_denied")) => Some(Err(Error::Cancelled)),
            (None, Some(_)) => Some(Err(Error::Protocol("it refused the connection"))),
            (Some(code), None) if is_handle(&code) => Some(Ok(code)),
            _ => None,
        }
    }
}
