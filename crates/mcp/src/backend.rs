//! Where MCP tool calls end up: a control-channel method call.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Value, json};

/// Reply payloads include base64-encoded previews and screenshots, unlike the small requests.
const MAX_REPLY: usize = 64 * 1024 * 1024;

/// Something that answers control-channel methods (`engine.execute`, `engine.commands`,
/// `ui.render`, `ui.screenshot`, `ui.key`, …). See `docs/control-protocol.md`.
pub trait Backend {
    /// Call one method. `Ok` carries the `result`, `Err` the error message.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String>;
    /// Optional structured validation details for the last call; consumed once. Existing
    /// backends and string-only errors keep their contract unchanged.
    fn take_error_details(&mut self) -> Option<Value> {
        None
    }
    /// Check and import on one engine. Backends that can switch engines or
    /// reconnect must keep both requests on the same connection.
    fn import_requiring(&mut self, option: &str, params: Value) -> Result<Value, String> {
        checked_import(option, params, |method, args| self.call(method, args))
    }
    /// True when a real UI is attached (`ui.inspect`, `ui.clickWidget`, `ui.pointer` … work).
    fn has_ui(&self) -> bool;
    /// Short human description ("headless", "remote 127.0.0.1:7980").
    fn describe(&self) -> String;
    /// Progress/cancellation for the next headless batch export. Other backends ignore it.
    fn set_progress(&mut self, _hook: Option<ProgressHook>) {}
    /// Start what waited for a task that has ended since. True while something still waits: the server asks again in a
    /// moment, as the next call may be long in coming. Only a session in this process needs it.
    fn pump(&mut self) -> bool {
        false
    }
    /// Whether a long export may run in this process, so the server gives it a progress hook
    /// ([`Self::set_progress`]): a session without a window does, an app's window reports its own.
    fn runs_exports_here(&self) -> bool {
        !self.has_ui()
    }
    /// The `agent_folders` tool's answer: Settings › AI Agents' folders, else the default agent
    /// folder `Documents/ArtCraft/Agents/LightCraft`.
    #[cfg(not(target_arch = "wasm32"))]
    fn agent_folders(&self) -> Value {
        let default = craft_control::agents::default_folder(crate::live::APP_NAME);
        crate::live::agent_folders(lightcraft_engine::config::config_dir().as_deref(), default.as_deref())
    }
}

/// `(completed photos, total photos, next filename)`. `(0, 0, "")` polls for cancellation during Update preflight.
/// False stops the export.
pub type ProgressHook = Box<dyn FnMut(usize, usize, &str) -> bool + Send>;

/// Older engines ignore unknown import options, even for moves that remove the originals.
pub(crate) fn checked_import(option: &str, params: Value, mut call: impl FnMut(&str, Value) -> Result<Value, String>) -> Result<Value, String> {
    let commands = call("engine.commands", json!({}))?;
    let spec = commands.as_array().and_then(|list| list.iter().find(|c| c["id"] == "library.import")).and_then(|c| c["params"].as_str());
    if !spec.is_some_and(|s| s.contains(&format!("{option}?:"))) {
        return Err(format!("The connected LightCraft does not advertise {option}. Update the app before importing."));
    }
    call("engine.execute", json!({"command":"library.import","params":params}))
}

/// A running LightCraft app, reached through its loopback control port.
pub struct Remote {
    addr: String,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
    next_id: u64,
    error_details: Option<Value>,
}

impl Remote {
    /// Connect to `addr` (e.g. `127.0.0.1:7980`), failing fast when nothing is listening.
    pub fn connect(addr: &str) -> std::io::Result<Self> {
        let mut r = Self { addr: addr.to_string(), conn: None, next_id: 1, error_details: None };
        r.reconnect()?;
        Ok(r)
    }

    /// A remote that connects on first use (the app may start after the MCP server).
    pub fn lazy(addr: &str) -> Self {
        Self { addr: addr.to_string(), conn: None, next_id: 1, error_details: None }
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    fn reconnect(&mut self) -> std::io::Result<()> {
        self.conn = None;
        let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, format!("cannot resolve {}", self.addr));
        for sa in self.addr.to_socket_addrs()? {
            match TcpStream::connect_timeout(&sa, Duration::from_millis(800)) {
                Ok(s) => {
                    s.set_nodelay(true).ok();
                    // The app answers within 60 s (its own timeout); leave headroom.
                    s.set_read_timeout(Some(Duration::from_secs(90))).ok();
                    let read = s.try_clone()?;
                    self.conn = Some((BufReader::new(read), s));
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Send one request line and read the reply line. On failure the flag says whether the request
    /// may have reached the app (written in full); only an unsent request is safe to resend.
    fn roundtrip(&mut self, line: &str, reconnect: bool) -> Result<String, (std::io::Error, bool)> {
        // A connection the app already closed (it restarted, or closed it after an error reply) is
        // replaced before anything is sent on it, so that case still reconnects without a resend.
        if self.conn.as_ref().is_some_and(|(reader, writer)| !reader.buffer().is_empty() || peer_closed(writer)) {
            self.conn = None;
        }
        if self.conn.is_none() && reconnect {
            self.reconnect().map_err(|e| (e, false))?;
        }
        let Some((reader, writer)) = self.conn.as_mut() else {
            return Err((std::io::Error::new(std::io::ErrorKind::NotConnected, "not connected"), false));
        };
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
        writer.write_all(&data).map_err(|e| (e, false))?;
        writer.flush().map_err(|e| (e, true))?;
        read_reply(reader, MAX_REPLY).map_err(|e| (e, true))
    }

    fn unknown_outcome(&self, method: &str, e: &std::io::Error) -> String {
        let addr = &self.addr;
        format!("lost the LightCraft app at {addr} after sending `{method}` ({e}); the outcome is unknown and it was not resent, check the app")
    }
}

fn read_reply(reader: &mut impl BufRead, max: usize) -> std::io::Result<String> {
    let mut reply = String::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(limit).read_line(&mut reply)?;
    if reply.ends_with('\n') {
        Ok(reply)
    } else if reply.len() > max {
        Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("control reply longer than {max} bytes")))
    } else {
        Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "control channel closed before a complete reply line"))
    }
}

fn parse_reply(reply: &str, id: u64) -> std::io::Result<Value> {
    let invalid = |message| std::io::Error::new(std::io::ErrorKind::InvalidData, message);
    let v: Value = serde_json::from_str(reply).map_err(|e| invalid(format!("bad reply from app: {e}")))?;
    let ok = v.get("ok").and_then(Value::as_bool);
    match v.get("id") {
        Some(reply_id) if reply_id.as_u64() == Some(id) => {}
        // The server refuses connections or malformed input before dispatch without an id.
        None if ok == Some(false) => {}
        _ => return Err(invalid(format!("control reply id does not match request {id}"))),
    }
    match ok {
        Some(true) if v.get("result").is_some() => Ok(v),
        Some(false) if v.get("error").and_then(Value::as_str).is_some() => Ok(v),
        _ => Err(invalid("control reply must contain boolean `ok` and a result or string error".to_string())),
    }
}

/// True when the app has closed `stream` (or it is unusable), checked without blocking or consuming data.
fn peer_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return true;
    }
    let mut byte = [0u8; 1];
    let open = matches!(stream.peek(&mut byte), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock);
    stream.set_nonblocking(false).is_err() || !open
}

/// The app's idle-close notice (`apps/lightcraft/src/control_server.rs`), matched when a reply lacks
/// the `closed` marker (an app from before it). Keep the two in step.
const IDLE_CLOSE_ERROR: &str = "control connection idle read timed out; closing the connection";

/// True for the app's idle-close notice: an id-less error the app writes when it closes a connection
/// on which it read nothing for its idle timeout. Read in reply to a request, it means the app closed
/// the connection without reading the request (the request crossed the notice), so nothing ran.
fn is_idle_close(reply: &Value) -> bool {
    reply.get("id").is_none()
        && reply.get("ok").and_then(Value::as_bool) == Some(false)
        && (reply.get("closed").and_then(Value::as_str) == Some("idle") || reply.get("error").and_then(Value::as_str) == Some(IDLE_CLOSE_ERROR))
}

/// Older windows ignore unknown command options. Use a distinct method so
/// that even a reconnect to an older app fails before it can change the catalog.
pub(crate) fn desktop_method<'a>(method: &'a str, request: &Value) -> &'a str {
    if matches!(method, "engine.execute" | "ui.menu.invoke" | "command") {
        let id = request["command"].as_str().or_else(|| request["id"].as_str());
        let options = &request["params"];
        match id {
            Some("library.emptyRecentlyDeleted") if options["files"] == "trash" => return "engine.executeWithTrash",
            Some("library.importLightroom" | "file.importLightroom") if options.get("fileTypes").is_some() => return "engine.executeWithFileTypes",
            Some("library.inspectLightroom") if options.get("typesOnly").is_some() => return "engine.executeWithFileTypes",
            // an older app samples the first corner alone and answers success
            Some("mask.sampleColor") if ["x2", "y2"].iter().any(|k| options.get(k).is_some_and(|v| !v.is_null())) => {
                return "engine.executeWithColorArea";
            }
            // an older app switches the warnings of both ends and answers success
            Some("view.clipping") if options.get("which").is_some_and(|v| !v.is_null()) => return "engine.executeWithClippingEnd",
            _ => {}
        }
    }
    method
}

impl Remote {
    fn request(&mut self, method: &str, params: Value, reconnect: bool) -> Result<Value, String> {
        self.error_details = None;
        let method = desktop_method(method, &params);
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        // Send again once, on a fresh connection, but only when the request never reached the app: it
        // could not be written (the app restarted), or the app's idle-close notice crossed it (the app
        // stopped reading before it arrived). After a full write anything else may mean the command
        // ran, so resending it could apply a mutation twice (toggle, undo, ...): report the unknown
        // outcome instead. One resend at most, whatever the reason, so this can't loop.
        let mut resent = false;
        let v = loop {
            let reply = match self.roundtrip(&line, reconnect) {
                Ok(r) => r,
                Err((e, sent)) => {
                    self.conn = None;
                    if sent {
                        return Err(self.unknown_outcome(method, &e));
                    }
                    if !reconnect {
                        return Err(format!(
                            "The checked LightCraft connection closed before import ({e}). Retry the import to check the app again."
                        ));
                    }
                    if resent {
                        return Err(format!("LightCraft app at {} is not reachable: {e} (start it with `lightcraft --control PORT`)", self.addr));
                    }
                    resent = true;
                    continue;
                }
            };
            let v = parse_reply(&reply, id).map_err(|e| {
                self.conn = None;
                self.unknown_outcome(method, &e)
            })?;
            if v.get("id").is_none() {
                self.conn = None;
                if reconnect && !resent && is_idle_close(&v) {
                    resent = true;
                    continue;
                }
            }
            break v;
        };
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            self.error_details = v.get("errorDetails").filter(|v| v.is_object()).cloned();
            Err(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string())
        }
    }
}

impl Backend for Remote {
    fn take_error_details(&mut self) -> Option<Value> {
        self.error_details.take()
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request(method, params, true)
    }

    fn import_requiring(&mut self, option: &str, params: Value) -> Result<Value, String> {
        // Only the read can reconnect. Even a safe-to-resend write needs a
        // fresh check if the app at this address changes.
        checked_import(option, params, |method, args| self.request(method, args, method == "engine.commands"))
    }

    fn has_ui(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        format!("remote {}", self.addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn older_windows_refuse_commands_with_unsupported_file_options() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut remote = Remote::connect(&listener.local_addr().unwrap().to_string()).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut writer, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            let mut ran = Vec::new();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                let request: Value = serde_json::from_str(&line).unwrap();
                line.clear();
                // An older app accepts ordinary commands but ignores unknown options.
                let reply = if matches!(request["method"].as_str(), Some("engine.execute" | "ui.menu.invoke" | "command")) {
                    ran.push(request["params"]["params"]["path"].clone());
                    json!({"id":request["id"], "ok":true, "result":"ran"})
                } else {
                    json!({"id":request["id"], "ok":false, "error":"unknown method"})
                };
                writeln!(writer, "{reply}").unwrap();
            }
            ran
        });
        for (method, command, options) in [
            ("engine.execute", "library.emptyRecentlyDeleted", json!({"files":"trash"})),
            ("engine.execute", "library.importLightroom", json!({"path":"filtered", "fileTypes":["arw"]})),
            ("ui.menu.invoke", "file.importLightroom", json!({"path":"filtered", "fileTypes":["psd"]})),
            ("command", "library.inspectLightroom", json!({"path":"count", "typesOnly":true})),
            ("engine.execute", "view.clipping", json!({"which":"shadows"})),
            ("ui.menu.invoke", "view.clipping", json!({"which":"highlights"})),
            ("command", "view.clipping", json!({"which":"nothing"})),
        ] {
            assert!(remote.call(method, json!({"command":command,"params":options})).is_err());
        }
        remote.call("engine.execute", json!({"command":"library.importLightroom","params":{"path":"all"}})).unwrap();
        // both ends together, with no end or a null one, is as it was
        remote.call("engine.execute", json!({"command":"view.clipping","params":{"which":null}})).unwrap();
        remote.call("engine.execute", json!({"command":"view.clipping"})).unwrap();
        drop(remote);
        assert_eq!(worker.join().unwrap(), [json!("all"), Value::Null, Value::Null]);
    }

    #[test]
    fn older_windows_cannot_accidentally_sample_one_point_for_an_area() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut remote = Remote::connect(&listener.local_addr().unwrap().to_string()).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut writer, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            let mut ran = Vec::new();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                let request: Value = serde_json::from_str(&line).unwrap();
                line.clear();
                // An older app accepts ordinary commands but ignores unknown options.
                let reply = if matches!(request["method"].as_str(), Some("engine.execute" | "ui.menu.invoke" | "command")) {
                    ran.push(request["params"]["params"].clone());
                    json!({"id":request["id"], "ok":true, "result":"ran"})
                } else {
                    json!({"id":request["id"], "ok":false, "error":"unknown method"})
                };
                writeln!(writer, "{reply}").unwrap();
            }
            ran
        });
        for method in ["engine.execute", "ui.menu.invoke", "command"] {
            for options in [json!({"x":0.1,"y":0.1,"x2":0.5,"y2":0.5}), json!({"x":0.1,"y":0.1,"y2":0.5})] {
                assert!(remote.call(method, json!({"command":"mask.sampleColor","params":options})).is_err());
            }
        }
        // a point (a corner that is null is none) runs as before
        let point = json!({"x":0.1,"y":0.1,"x2":null,"y2":null});
        remote.call("engine.execute", json!({"command":"mask.sampleColor","params":point.clone()})).unwrap();
        drop(remote);
        assert_eq!(worker.join().unwrap(), [point]);
    }

    fn with_reply(reply: &[u8], check: impl FnOnce(&mut Remote, Result<Value, String>)) {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let reply = reply.to_vec();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(request["id"], 1);
            writer.write_all(&reply).unwrap();
            writer.shutdown(std::net::Shutdown::Write).unwrap();
            let mut extra = String::new();
            assert_eq!(reader.read_line(&mut extra).unwrap(), 0, "request was resent on the same connection");
            listener
        });
        let mut remote = Remote::lazy(&addr);
        let result = remote.call("engine.execute", json!({"command": "edit.undo"}));
        check(&mut remote, result);
        drop(remote);
        let listener = worker.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "request was resent on a new connection");
    }

    /// Remote clients retain optional details without changing string-only error handling.
    #[test]
    fn remote_keeps_optional_face_error_details_but_preserves_the_error_string() {
        with_reply(
            br#"{"id":1,"ok":false,"error":"reload faces","errorDetails":{"code":"staleSelection","field":"rect","target":2}}
"#,
            |remote, result| {
                assert_eq!(result, Err("reload faces".into()));
                assert_eq!(remote.take_error_details(), Some(json!({"code":"staleSelection","field":"rect","target":2})));
                assert!(remote.take_error_details().is_none());
            },
        );
    }

    #[test]
    fn mismatched_reply_id_is_rejected_without_resending() {
        with_reply(b"{\"id\":999,\"ok\":true,\"result\":\"unrelated\"}\n", |remote, result| {
            let err = result.unwrap_err();
            assert!(err.contains("outcome is unknown"), "{err}");
            assert!(remote.conn.is_none(), "discard the untrustworthy connection");
        });
    }

    #[test]
    fn unterminated_reply_is_rejected_without_resending() {
        with_reply(b"{\"id\":1,\"ok\":true,\"result\":7}", |remote, result| {
            let err = result.unwrap_err();
            assert!(err.contains("outcome is unknown"), "{err}");
            assert!(remote.conn.is_none(), "discard the incomplete response");
        });
    }

    #[test]
    fn malformed_replies_are_rejected_without_resending() {
        for reply in [
            "not JSON\n",
            "[]\n",
            "{\"id\":1,\"ok\":\"true\",\"result\":7}\n",
            "{\"id\":1,\"result\":7}\n",
            "{\"id\":1,\"ok\":true}\n",
            "{\"ok\":true,\"result\":7}\n",
            "{\"id\":null,\"ok\":true,\"result\":7}\n",
            "{\"id\":\"1\",\"ok\":true,\"result\":7}\n",
            "{\"id\":1.0,\"ok\":true,\"result\":7}\n",
            "{\"id\":999,\"ok\":false,\"error\":\"unrelated\"}\n",
            "{\"id\":1,\"ok\":false}\n",
            "{\"id\":1,\"ok\":false,\"error\":7}\n",
            "{\"ok\":false}\n",
        ] {
            with_reply(reply.as_bytes(), |remote, result| {
                let err = result.unwrap_err();
                assert!(err.contains("outcome is unknown"), "{reply}: {err}");
                assert!(remote.conn.is_none());
            });
        }
        with_reply(b"\xff\n", |remote, result| {
            assert!(result.unwrap_err().contains("outcome is unknown"));
            assert!(remote.conn.is_none());
        });
    }

    #[test]
    fn valid_replies_and_errors_are_preserved() {
        for (reply, expected) in [
            ("{\"id\":1,\"ok\":true,\"result\":7}\n", Ok(json!(7))),
            ("{\"id\":1,\"ok\":true,\"result\":null}\r\n", Ok(Value::Null)),
            ("{\"id\":1,\"ok\":false,\"error\":\"unknown command\"}\n", Err("unknown command".to_string())),
            ("{\"ok\":false,\"error\":\"too many control connections\"}\n", Err("too many control connections".to_string())),
            // The idle-close text in reply to the request (it has the id) is the command's own error.
            (
                "{\"id\":1,\"ok\":false,\"error\":\"control connection idle read timed out; closing the connection\"}\n",
                Err(IDLE_CLOSE_ERROR.to_string()),
            ),
        ] {
            with_reply(reply.as_bytes(), |remote, result| {
                assert_eq!(result, expected);
                assert_eq!(remote.conn.is_none(), !reply.contains("\"id\""));
            });
        }
    }

    #[test]
    fn reply_line_is_bounded_and_requires_a_newline() {
        let reply = b"{\"id\":1,\"ok\":true,\"result\":7}\n";
        let payload_len = reply.len() - 1;
        assert_eq!(read_reply(&mut reply.as_slice(), payload_len).unwrap().as_bytes(), reply);
        assert_eq!(read_reply(&mut reply.as_slice(), payload_len - 1).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(read_reply(&mut &reply[..payload_len], payload_len).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(read_reply(&mut &b""[..], payload_len).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        let mut oversized = std::io::Cursor::new(vec![b'x'; 100]);
        assert_eq!(read_reply(&mut oversized, 10).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(oversized.position(), 11, "read only the bound plus one byte");
    }

    #[test]
    fn preview_sized_replies_use_the_documented_limit() {
        let input = std::io::repeat(b'x').take(MAX_REPLY as u64).chain(std::io::Cursor::new(b"\n"));
        let reply = read_reply(&mut BufReader::new(input), MAX_REPLY).unwrap();
        assert_eq!(reply.len(), MAX_REPLY + 1);
        assert!(reply.ends_with('\n'));
        let mut oversized = BufReader::new(std::io::repeat(b'x'));
        assert_eq!(read_reply(&mut oversized, MAX_REPLY).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn consecutive_replies_match_their_requests_on_one_connection() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            for id in 1..=2 {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["id"], id);
                writeln!(writer, "{}", json!({"id": id, "ok": true, "result": id})).unwrap();
            }
        });
        let mut remote = Remote::lazy(&addr);
        for id in 1..=2 {
            assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(id));
        }
        worker.join().unwrap();
    }

    #[test]
    fn lost_reply_is_not_resent() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            // Every connection: read the request, count it, drop without replying.
            while let Ok((s, _)) = listener.accept() {
                let mut line = String::new();
                if BufReader::new(s).read_line(&mut line).unwrap_or(0) > 0 {
                    seen2.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        let mut remote = Remote::lazy(&addr);
        let err = remote.call("engine.execute", json!({})).unwrap_err();
        assert!(err.contains("outcome is unknown"), "{err}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn connection_closed_by_app_reconnects_before_sending() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            // Every connection: answer one request, then close (as after an app restart).
            while let Ok((s, _)) = listener.accept() {
                let mut writer = s.try_clone().unwrap();
                let mut line = String::new();
                if BufReader::new(s).read_line(&mut line).unwrap_or(0) > 0 {
                    seen2.fetch_add(1, Ordering::SeqCst);
                    let request: Value = serde_json::from_str(&line).unwrap();
                    writeln!(writer, "{}", json!({"id": request["id"], "ok": true, "result": 7})).unwrap();
                }
            }
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(7));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(remote.call("engine.commands", json!({})).unwrap(), json!(7));
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }

    /// Accept the next connection within 5 s, as a blocking stream with a 3 s read timeout.
    fn accept(listener: &TcpListener) -> (BufReader<TcpStream>, TcpStream) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        // BSD kernels (macOS, FreeBSD) let an accepted socket inherit the listener's non-blocking flag.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        (BufReader::new(stream.try_clone().unwrap()), stream)
    }

    fn read_request(reader: &mut BufReader<TcpStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// The app's idle-close notice, as `apps/lightcraft/src/control_server.rs` writes it.
    fn idle_notice() -> Value {
        json!({"ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"})
    }

    #[test]
    fn a_checked_import_cannot_be_replayed_on_a_different_desktop() {
        let _serial = crate::serial_sockets_and_children();
        // Discover the tool on another engine first. The remote still needs its own
        // capability check, separate from the lookup used to repair tool arguments.
        crate::tools::command_tools(&mut crate::Headless::demo()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut reader, mut writer) = accept(&listener);
            let check = read_request(&mut reader);
            assert_eq!(check["method"], "engine.commands");
            let commands = json!([{"id":"library.import","params":"{event?: string}"}]);
            writeln!(writer, "{}", json!({"id":check["id"], "ok":true, "result":commands})).unwrap();
            let import = read_request(&mut reader);
            assert_eq!(import["method"], "engine.execute");
            assert_eq!(import["params"]["command"], "library.import");
            assert_eq!(import["params"]["params"]["event"], "Trip");
            // The import crossed an idle close. A different desktop now owns this address.
            writeln!(writer, "{}", idle_notice()).unwrap();
            drop((reader, writer));
            let (mut reader, mut writer) = accept(&listener);
            let next = read_request(&mut reader);
            writeln!(writer, "{}", json!({"id":next["id"], "ok":true, "result":[]})).unwrap();
            next["method"].clone()
        });
        let mut remote = Remote::lazy(&addr);
        let args = json!({"paths":["card/one.png"],"mode":"move","event":"Trip","organize":"{event}"});
        let result = crate::call_tool(&mut remote, "cmd_library_import", &args);
        if result.is_error {
            // A new call may reconnect normally.
            let _ = remote.call("engine.commands", json!({}));
        }
        assert_eq!(server.join().unwrap(), "engine.commands");
        assert!(result.is_error);
    }

    /// Issue #3069. The app closes an idle connection with an id-less notice. Either the notice
    /// arrives before the next request (the client sees the close and reconnects before sending),
    /// or the request crosses it (sent just as the app stopped reading): the notice then comes
    /// back as the request's reply although the app never ran it, so the client sends it once more
    /// on a new connection. Both orders are forced here, so the test does not depend on timing.
    #[test]
    fn idle_close_reconnects_without_replaying_a_command() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (closed, expired) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut ran = Vec::new();
            let mut run = |request: &Value, writer: &mut TcpStream| {
                ran.push(request["id"].as_u64().unwrap());
                writeln!(writer, "{}", json!({"id": request["id"], "ok": true, "result": ran.len()})).unwrap();
            };

            // 1. Idle with nothing sent: the notice (in an older app's form, without `closed`) and
            //    the close reach the client before its next request.
            let (mut reader, mut writer) = accept(&listener);
            run(&read_request(&mut reader), &mut writer);
            writer.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            let mut line = String::new();
            let error = reader.read_line(&mut line).unwrap_err();
            assert!(matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut));
            assert!(line.is_empty(), "no command is resent while idle");
            writeln!(writer, "{}", json!({"ok": false, "error": IDLE_CLOSE_ERROR})).unwrap();
            drop((reader, writer));
            closed.send(()).unwrap();

            // 2. The client reconnected before sending. Its next request crosses the notice: the
            //    app's read timed out just before the request arrived, so it is not run. (Reading
            //    it here only shows that it was sent on this connection and keeps the close clean.)
            let (mut reader, mut writer) = accept(&listener);
            run(&read_request(&mut reader), &mut writer);
            let crossed = read_request(&mut reader);
            writeln!(writer, "{}", idle_notice()).unwrap();
            drop((reader, writer));

            // 3. The crossed request, sent once more on a new connection, and nothing after it.
            let (mut reader, mut writer) = accept(&listener);
            let resent = read_request(&mut reader);
            assert_eq!(resent, crossed, "the same request is sent again");
            run(&resent, &mut writer);
            line.clear();
            assert_eq!(reader.read_line(&mut line).unwrap(), 0, "nothing else arrives: {line}");
            ran
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(1));
        expired.recv_timeout(Duration::from_secs(5)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !remote.conn.as_ref().is_some_and(|(_, writer)| peer_closed(writer)) {
            assert!(std::time::Instant::now() < deadline, "the idle close never reached the client");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(2));
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})).unwrap(), json!(3));
        drop(remote);
        assert_eq!(server.join().unwrap(), [1, 2, 3], "each command ran once");
    }

    /// The resend after an idle close happens once: a second notice is the call's error.
    #[test]
    fn idle_close_is_resent_only_once() {
        let _serial = crate::serial_sockets_and_children();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut reader, mut writer) = accept(&listener);
                assert_eq!(read_request(&mut reader)["id"], 1);
                writeln!(writer, "{}", idle_notice()).unwrap();
            }
            listener
        });
        let mut remote = Remote::lazy(&addr);
        assert_eq!(remote.call("engine.execute", json!({"command": "edit.undo"})), Err(IDLE_CLOSE_ERROR.to_string()));
        assert!(remote.conn.is_none(), "the closed connection is not reused");
        drop(remote);
        let listener = server.join().unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "a third connection was opened");
    }

    #[test]
    fn only_the_idle_close_notice_counts_as_undelivered() {
        let idle = [
            json!({"ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"}),
            // an app from before the `closed` marker
            json!({"ok": false, "error": IDLE_CLOSE_ERROR}),
            // the marker decides when present, whatever the wording
            json!({"ok": false, "error": "idle, closing", "closed": "idle"}),
        ];
        for reply in idle {
            assert!(is_idle_close(&reply), "{reply}");
        }
        let delivered = [
            // a reply to the request itself
            json!({"id": 1, "ok": false, "error": IDLE_CLOSE_ERROR}),
            json!({"id": 1, "ok": false, "error": IDLE_CLOSE_ERROR, "closed": "idle"}),
            // other refusals and closes
            json!({"ok": false, "error": "too many control connections"}),
            json!({"ok": false, "error": "bad JSON; closing the connection"}),
            json!({"ok": false, "error": "bad JSON; closing the connection", "closed": "junk"}),
            json!({"ok": false, "error": format!("{IDLE_CLOSE_ERROR}.")}),
            json!({"ok": true, "result": IDLE_CLOSE_ERROR, "closed": "idle"}),
        ];
        for reply in delivered {
            assert!(!is_idle_close(&reply), "{reply}");
        }
    }

    #[test]
    fn unreachable_app_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let err = Remote::lazy(&addr).call("engine.commands", json!({})).unwrap_err();
        assert!(err.contains("not reachable"), "{err}");
    }
}
