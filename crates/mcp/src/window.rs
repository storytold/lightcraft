//! The open window's agent server, as `lightcraft-cli mcp` signs in to it: the challenge handshake
//! of `craft_automation::security` (`auth.challenge {clientNonce}`, then `auth {proof}`), in which
//! the app proves it holds the token first and the token never crosses the wire, then one JSON
//! line per call (see `docs/control-protocol.md` › Agents in the open window).

use std::io::{BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use craft_automation::security::{self, LineRead, ProofRole};
use serde_json::{Value, json};

/// How long the connection may take: the server is on loopback.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
/// How long a reply may take: the app gives up on a request after 60 s and says so first.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// The longest reply line read; the app's agent server sends at most 8 MiB.
const MAX_REPLY: usize = 64 * 1024 * 1024;

/// One signed-in connection to the window.
pub struct WindowConnection {
    /// The socket, read through the buffer and written through `get_mut`: one handle, no clone (on
    /// Windows a cloned socket is inheritable, and the CLI may start the app).
    stream: BufReader<TcpStream>,
    next_id: u64,
    /// A read or write failed: no reply can be told apart from the next one any more.
    broken: bool,
    error_details: Option<Value>,
}

impl WindowConnection {
    /// Connect to `addr` and sign in with `token`. A server that can't prove it holds the token is
    /// refused before anything derived from it is sent.
    pub fn sign_in(addr: SocketAddr, token: &str) -> Result<Self, String> {
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| format!("LightCraft at {addr} is not reachable: {e}"))?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(CALL_TIMEOUT)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(security::IO_TIMEOUT)).map_err(|e| e.to_string())?;
        let mut conn = WindowConnection { stream: BufReader::new(stream), next_id: 0, broken: false, error_details: None };
        let refused = |why: &str| format!("LightCraft at {addr} refused the agent sign-in: {why}");
        let client_nonce = security::generate_nonce().map_err(|e| e.to_string())?;
        let challenge = conn.round_trip(security::CHALLENGE_METHOD, json!({"clientNonce": client_nonce})).map_err(|e| refused(&e))?;
        let server_nonce = challenge["serverNonce"].as_str().unwrap_or_default();
        let server_proof = challenge["serverProof"].as_str().unwrap_or_default();
        if !security::proof_matches(token, ProofRole::Server, &client_nonce, server_nonce, server_proof) {
            return Err(format!("the program on {addr} did not prove it holds LightCraft's agent token; it is not LightCraft"));
        }
        let proof = security::handshake_proof(token, ProofRole::Client, &client_nonce, server_nonce).map_err(|e| e.to_string())?;
        conn.round_trip(security::AUTH_METHOD, json!({"proof": proof})).map_err(|e| refused(&e))?;
        Ok(conn)
    }

    /// Whether a call can be sent now: not when a read or write failed, the app closed the
    /// connection (it does after a while idle), or bytes arrived that no call asked for.
    pub fn is_usable(&self) -> bool {
        let socket = self.stream.get_ref();
        if self.broken || !self.stream.buffer().is_empty() || socket.set_nonblocking(true).is_err() {
            return false;
        }
        let probe = socket.peek(&mut [0]);
        socket.set_nonblocking(false).is_ok() && probe.is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
    }

    /// Take the structured details from the last failed call, when the window sent them.
    pub fn take_error_details(&mut self) -> Option<Value> {
        self.error_details.take()
    }

    /// One method: `Ok(result)` for `"ok": true`, else the reply's `error`. After a failed read or
    /// write the connection is broken and every later call fails, so a late reply can't answer the
    /// wrong call.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.error_details = None;
        if self.broken {
            return Err("the connection to LightCraft was lost".into());
        }
        self.round_trip(crate::backend::desktop_method(method, &params), params)
    }

    fn round_trip(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        if let Err(e) = writeln!(self.stream.get_mut(), "{line}").and_then(|()| self.stream.get_mut().flush()) {
            self.broken = true;
            return Err(format!("couldn't send `{method}` to LightCraft: {e}"));
        }
        let mut text = String::new();
        loop {
            match security::read_bounded_line(&mut self.stream, &mut text, MAX_REPLY) {
                Ok(LineRead::Line) => {}
                Ok(LineRead::Eof) => {
                    self.broken = true;
                    return Err(format!("LightCraft closed the connection before answering `{method}`; it may have run"));
                }
                Ok(LineRead::TooLong) => {
                    self.broken = true;
                    return Err(format!("LightCraft's answer to `{method}` is longer than {MAX_REPLY} bytes"));
                }
                Err(e) => {
                    self.broken = true;
                    return Err(format!("no answer from LightCraft to `{method}`: {e}; it may have run"));
                }
            }
            let Ok(reply) = serde_json::from_str::<Value>(text.trim_end()) else {
                self.broken = true;
                return Err(format!("LightCraft's answer to `{method}` is not JSON"));
            };
            // a reply to an earlier call that gave up waiting, or the server's note before it closes
            if reply["id"] != json!(id) && !reply["id"].is_null() {
                continue;
            }
            return if reply["ok"] == json!(true) {
                Ok(reply.get("result").cloned().unwrap_or(Value::Null))
            } else {
                self.error_details = reply.get("errorDetails").filter(|v| v.is_object()).cloned();
                Err(reply["error"].as_str().unwrap_or("LightCraft refused the request").to_string())
            };
        }
    }
}
