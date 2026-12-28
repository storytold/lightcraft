//! JSON-RPC 2.0 framing and the MCP lifecycle / tools / resources methods.

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod progress;

use serde_json::{Value, json};

use crate::backend::Backend;
use crate::tools::{ToolResult, call_tool_with_access, check_args, doc_inspect, resolve_alias, tool_definitions};

/// The MCP revision we implement.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Revisions we can speak; anything else negotiates down to [`PROTOCOL_VERSION`].
const SUPPORTED_VERSIONS: &[&str] = &[PROTOCOL_VERSION, "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const RESOURCE_NOT_FOUND: i64 = -32002;

const INSTRUCTIONS: &str = "LightCraft is a non-destructive photo library and raw developer (a Lightroom alternative). \
Photos have integer ids; most editing acts on the *active* photo (`set_develop`, `crop` and `export` with an explicit photo id end the current edit interaction, replace the selection with that one photo and make it active; `get_develop` and `render_photo` do not change the selection; the resources `lightcraft://photo/{id}` and `lightcraft://develop/{id}` read any photo without changing it). \
Typical loop: query_photos → select_photos (or pass id) → list_controls → set_develop {values: {\"light.exposure\": 0.5}} → \
render_preview to look at the result → export. Positions (crop rects, mask points, brush strokes) are normalized image \
coordinates 0..1 with the origin at the top-left. Every action is a command: command_list shows ids and parameter \
docs; command_run {id, params} runs any of them; command_batch runs steps in order. Inspect with doc_inspect. Edits are undoable (undo / redo).";

/// Resource URIs.
pub const DOCUMENT_URI: &str = "lightcraft://document";
pub const COMMANDS_URI: &str = "lightcraft://commands";
pub const LIBRARY_URI: &str = "lightcraft://library";
pub const PHOTOS_URI: &str = "lightcraft://photos";
pub const PHOTO_URI: &str = "lightcraft://photo/active";
pub const DEVELOP_URI: &str = "lightcraft://develop/active";
pub const CONTROLS_URI: &str = "lightcraft://controls";
/// Resource templates: any photo by id, without changing the selection.
pub const PHOTO_TEMPLATE: &str = "lightcraft://photo/{id}";
pub const DEVELOP_TEMPLATE: &str = "lightcraft://develop/{id}";

/// An MCP server bound to one backend.
pub struct Server {
    backend: Box<dyn Backend>,
    initialized: bool,
    command_tools: bool,
    allow_trash: bool,
    /// The last `tools/list` could not include the command tools (the backend was unreachable).
    commands_unlisted: bool,
    /// Notifications queued for the client, drained by [`Self::take_notifications`].
    outbox: Vec<String>,
    wire: Option<progress::Wire>,
    current: Option<(Value, Option<Value>)>,
    suppress: Arc<AtomicBool>,
    /// What went wrong while the session was set up (a photo folder only partly read): said in `initialize`, since a
    /// client may show only the protocol replies, never stderr.
    startup_warnings: Vec<String>,
}

fn response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

fn resource(uri: &str, name: &str, title: &str, description: &str) -> Value {
    json!({"uri": uri, "name": name, "title": title, "description": description, "mimeType": "application/json"})
}

fn resource_template(uri_template: &str, name: &str, title: &str, description: &str) -> Value {
    json!({"uriTemplate": uri_template, "name": name, "title": title, "description": description, "mimeType": "application/json"})
}

/// A photo id in a resource URI: digits only (no sign, no extra path segments).
fn photo_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

impl Server {
    pub fn new(backend: Box<dyn Backend>) -> Self {
        Self {
            backend,
            initialized: false,
            command_tools: true,
            allow_trash: false,
            commands_unlisted: false,
            outbox: Vec::new(),
            wire: None,
            current: None,
            suppress: Arc::new(AtomicBool::new(false)),
            startup_warnings: Vec::new(),
        }
    }

    /// Warnings from setting up the session (a photo folder only partly read), for the client: the `initialize`
    /// reply's instructions carry them, so a partial start isn't answered as a plain success.
    pub fn with_startup_warnings(mut self, warnings: Vec<String>) -> Self {
        self.startup_warnings = warnings;
        self
    }

    /// Whether `tools/list` includes one `cmd_*` tool per registered command (the library default is true;
    /// `lightcraft-cli mcp` turns it off unless given `--command-tools`).
    /// Off, every command stays reachable through `command_run`.
    pub fn with_command_tools(mut self, on: bool) -> Self {
        self.command_tools = on;
        self
    }

    /// Grant this server permission to invoke commands that remove original files.
    pub fn with_trash_files(mut self, allow: bool) -> Self {
        self.allow_trash = allow;
        self
    }

    pub fn backend(&mut self) -> &mut dyn Backend {
        self.backend.as_mut()
    }

    /// Whether the client has sent `notifications/initialized`.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Serve newline-delimited JSON-RPC until `input` closes. Logs go to stderr only (stdout is
    /// the protocol stream). The scoped input worker must reach EOF or an input error before
    /// this returns, including on output failure: callers must unblock their own input.
    /// For a process serving stdin, use [`Self::serve_stdio`] instead.
    pub fn serve(&mut self, input: impl BufRead + Send, output: impl Write + Send) -> std::io::Result<()> {
        self.serve_wire(input, output)
    }

    /// Drain the notifications the server queued while handling requests (currently
    /// `notifications/tools/list_changed`, once the command tools become listable). Send each line
    /// to the client after the reply that [`Self::handle_line`] returned; [`Self::serve`] does this itself.
    pub fn take_notifications(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// Handle one line; returns the reply line (None for notifications and blank lines).
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(Value::Array(batch)) => {
                // Batches were removed in 2025-06-18; still answer older clients sensibly.
                if batch.is_empty() {
                    Some(error(Value::Null, INVALID_REQUEST, "empty batch"))
                } else {
                    let replies: Vec<Value> = batch.into_iter().filter_map(|m| self.handle(m)).collect();
                    (!replies.is_empty()).then_some(Value::Array(replies))
                }
            }
            Ok(msg) => self.handle(msg),
            Err(e) => Some(error(Value::Null, PARSE_ERROR, format!("parse error: {e}"))),
        };
        reply.map(|r| r.to_string())
    }

    /// Handle one JSON-RPC message; `None` for notifications and responses.
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(o) = &msg else { return Some(error(Value::Null, INVALID_REQUEST, "message must be an object")) };
        let id = o.get("id").cloned();
        let Some(method) = o.get("method").and_then(Value::as_str) else {
            // A response to a server→client request (we send none) — ignore; anything else is invalid.
            if o.contains_key("result") || o.contains_key("error") {
                return None;
            }
            return Some(error(id.filter(|i| i.is_string() || i.is_number()).unwrap_or(Value::Null), INVALID_REQUEST, "missing `method`"));
        };
        let params = o.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            self.notification(method, &params);
            return None;
        };
        if !(id.is_string() || id.is_number()) {
            return Some(error(Value::Null, INVALID_REQUEST, "`id` must be a string or number"));
        }
        if !(params.is_object() || params.is_null()) {
            return Some(error(id, INVALID_PARAMS, "`params` must be an object"));
        }
        let token = params.get("_meta").and_then(|m| m.get("progressToken")).filter(|t| t.is_string() || t.is_number()).cloned();
        self.current = Some((id.clone(), token));
        self.suppress.store(false, Ordering::Relaxed);
        let result = self.request(method, &params);
        self.current = None;
        if matches!(method, "tools/call" | "resources/read") {
            self.announce_commands_when_listable();
        }
        if self.suppress.swap(false, Ordering::Relaxed) {
            return None;
        }
        Some(match result {
            Ok(mut r) => {
                modern_result_fields(method, &params, &mut r);
                response(id, r)
            }
            Err((code, m)) => error(id, code, m),
        })
    }

    fn notification(&mut self, method: &str, _params: &Value) {
        match method {
            "notifications/initialized" => self.initialized = true,
            "notifications/cancelled" | "notifications/progress" | "notifications/roots/list_changed" => {}
            other => log::debug!("ignoring notification {other}"),
        }
    }

    fn request(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION);
                let version = if SUPPORTED_VERSIONS.contains(&asked) { asked } else { PROTOCOL_VERSION };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": self.command_tools}, "resources": {"subscribe": false, "listChanged": false}},
                    "serverInfo": {"name": "lightcraft", "title": "LightCraft", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": self.instructions(),
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                let command_tools = self.command_tools;
                let (tools, unlisted) = self.guarded(|b| tool_definitions(b, command_tools)).map_err(|e| (INTERNAL_ERROR, e))?;
                self.note_unlisted(unlisted);
                Ok(json!({"tools": tools}))
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).ok_or((INVALID_PARAMS, "missing tool `name`".to_string()))?;
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let (name, args) = resolve_alias(name, &args).map_err(|e| (INVALID_PARAMS, e))?;
                check_args(name, &args).map_err(|e| (INVALID_PARAMS, e))?;
                let export = matches!(name, "export" | "cmd_app_export") || (name == "command_run" && args["id"] == "app.export");
                let inspect = name == "cmd_library_inspectLightroom" || (name == "command_run" && args["id"] == "library.inspectLightroom");
                let hook = if (export || inspect) && self.backend.runs_exports_here() { self.progress_hook() } else { None };
                let allow_trash = self.allow_trash;
                let result = self.guarded(|b| {
                    b.set_progress(hook);
                    call_tool_with_access(b, name, &args, allow_trash)
                });
                let clear = self.guarded(|b| b.set_progress(None));
                let result = match (result, clear) {
                    (Ok(result), Ok(())) => result,
                    (Err(error), _) | (_, Err(error)) => ToolResult::error(error),
                };
                Ok(result.to_value())
            }
            "resources/list" => Ok(json!({"resources": [
                resource(DOCUMENT_URI, "document", "Library document", "Library state and counts (same as doc_inspect)"),
                resource(COMMANDS_URI, "commands", "Command catalog", "Every command (same as command_list)"),
                resource(LIBRARY_URI, "library", "Library state", "Current source, filter, sort, selection, active photo/mask and undo/redo labels (library.state)"),
                resource(PHOTOS_URI, "photos", "Photos in view", "The photos in the current view with ids, ratings, flags and metadata (catalog.query)"),
                resource(PHOTO_URI, "active-photo", "Active photo", "Everything about the active photo: file, metadata, develop settings, albums, history (photo.inspect)"),
                resource(DEVELOP_URI, "develop", "Develop settings", "The active photo's full develop settings JSON (develop.get)"),
                resource(CONTROLS_URI, "controls", "Develop controls", "Every develop slider with id, range, default and current value (develop.controls)"),
            ]})),
            "resources/templates/list" => Ok(json!({"resourceTemplates": [
                resource_template(PHOTO_TEMPLATE, "photo", "Photo by id", "Everything about one photo, by id; the selection is unchanged (photo.inspect)"),
                resource_template(DEVELOP_TEMPLATE, "develop-by-id", "Develop settings by id", "One photo's full develop settings JSON, by id; the selection is unchanged (develop.get)"),
            ]})),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or((INVALID_PARAMS, "missing `uri`".to_string()))?;
                // `lightcraft://photo/<id>` and `lightcraft://develop/<id>`: the command with `{id}` (no selection change)
                let by_id = |prefix: &str, cmd: &'static str| Some((cmd, photo_id(uri.strip_prefix(prefix)?)?));
                let (cmd, id) = match uri {
                    DOCUMENT_URI | COMMANDS_URI => ("", None),
                    LIBRARY_URI => ("library.state", None),
                    PHOTOS_URI => ("catalog.query", None),
                    PHOTO_URI => ("photo.inspect", None),
                    DEVELOP_URI => ("develop.get", None),
                    CONTROLS_URI => ("develop.controls", None),
                    _ => match by_id("lightcraft://photo/", "photo.inspect").or_else(|| by_id("lightcraft://develop/", "develop.get")) {
                        Some((cmd, id)) => (cmd, Some(id)),
                        None => return Err((RESOURCE_NOT_FOUND, format!("resource not found: {uri}"))),
                    },
                };
                let v = self
                    .guarded(|b| match uri {
                        DOCUMENT_URI => doc_inspect(b),
                        COMMANDS_URI => b.call("engine.commands", json!({})),
                        _ => b.call("engine.execute", json!({"command": cmd, "params": id.map_or(json!({}), |id| json!({"id": id}))})),
                    })
                    .and_then(|v| v)
                    .map_err(|e| {
                        if id.is_some() && e.contains("no such photo") {
                            (RESOURCE_NOT_FOUND, format!("resource not found: {uri}"))
                        } else {
                            (INTERNAL_ERROR, e)
                        }
                    })?;
                Ok(json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}]}))
            }
            other => Err((METHOD_NOT_FOUND, format!("method not found: {other}"))),
        }
    }
}

impl Server {
    /// Remember whether `tools/list` lacked the command tools. The reason goes to stderr once per failure state.
    fn note_unlisted(&mut self, unlisted: Option<String>) {
        if let Some(reason) = &unlisted
            && !self.commands_unlisted
        {
            eprintln!("lightcraft-cli mcp: command tools could not be listed ({reason}); will announce them when LightCraft is reachable");
        }
        self.commands_unlisted = unlisted.is_some();
    }

    /// The `initialize` reply's instructions: how to use the server, its backend, and what went wrong at startup.
    fn instructions(&self) -> String {
        let mut text = format!("{INSTRUCTIONS} Backend: {}.", self.backend.describe());
        if !self.startup_warnings.is_empty() {
            text.push_str(&format!(" Startup warnings (the library may be missing photos): {}.", self.startup_warnings.join("; ")));
        }
        text
    }

    /// After a failed command listing, probe the backend; once it answers, queue `tools/list_changed` (once).
    fn announce_commands_when_listable(&mut self) {
        if !self.commands_unlisted {
            return;
        }
        if matches!(self.guarded(|b| b.call("engine.commands", json!({}))), Ok(Ok(Value::Array(_)))) {
            self.commands_unlisted = false;
            self.outbox.push(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string());
        }
    }

    /// Escaped backend panics become errors; subsequent requests can keep using the session.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut dyn Backend) -> T) -> Result<T, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self.backend.as_mut()))).map_err(|p| {
            let message =
                p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
            format!("internal error: {message}")
        })
    }
}

/// Per-request protocol metadata leaves initialize-based clients' result shapes unchanged.
fn modern_result_fields(method: &str, params: &Value, result: &mut Value) {
    let modern = params.pointer("/_meta/io.modelcontextprotocol~1protocolVersion").and_then(Value::as_str).is_some_and(|v| v >= "2026-07-28");
    let ttl = match method {
        "tools/list" | "resources/list" | "resources/templates/list" => Some(600_000),
        "resources/read" => Some(0),
        "tools/call" => None,
        _ => return,
    };
    let Some(obj) = result.as_object_mut().filter(|_| modern) else {
        return;
    };
    obj.insert("resultType".into(), json!("complete"));
    if let Some(ttl) = ttl {
        obj.insert("ttlMs".into(), json!(ttl));
        obj.insert("cacheScope".into(), json!("private"));
    }
}
