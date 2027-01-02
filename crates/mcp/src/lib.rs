//! LightCraft's MCP server.
//!
//! [Model Context Protocol](https://modelcontextprotocol.io) over stdio: newline-delimited
//! JSON-RPC 2.0, hand-written (no async runtime). The server exposes LightCraft as MCP tools and
//! resources and forwards everything to a [`Backend`]:
//!
//! - [`Remote`] talks to a running desktop app through its loopback JSON-lines control channel
//!   (`lightcraft --control 7980`): one `{"id","method","params"}` line in, one
//!   `{"id","ok","result"|"error"}` line out (see `docs/control-protocol.md`).
//! - [`Headless`] hosts an in-process [`lightcraft_engine::Session`] and answers the same
//!   control-channel method names itself (rendering with the engine's pipeline and encoding with
//!   `lightcraft-codecs`), so agents can develop photos and look at the result without a window.
//!
//! - [`live::Live`] (plain `lightcraft-cli mcp` with the suite's `AI-MCP` flag) sends each call to
//!   the open window while the ArtCraft Launcher's switch lets agents use LightCraft, found through
//!   the connection file the app publishes, and otherwise to a [`Headless`] session.
//!
//! Entry points: [`Server::serve_stdio`] (process stdin), [`Server::serve`] (caller-managed
//! streams), and [`Server::handle_line`] (one message).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod backend;
mod base64;
mod command_params;
mod headless;
#[cfg(not(target_arch = "wasm32"))]
pub mod live;
mod server;
mod tools;
#[cfg(not(target_arch = "wasm32"))]
mod window;

pub use backend::{Backend, ProgressHook, Remote};
pub use base64::{base64_decode, base64_encode};
pub use headless::{Headless, encode_image, expand_paths, expand_startup_paths, write_image};
pub use server::{PROTOCOL_VERSION, Server};
pub use tools::{COMMAND_TOOL_PREFIX, ToolResult, call_tool, command_tool_name, helper_tools, tool_definitions};

/// Whether a command's result carries `notSaved` (the library couldn't be saved) beside what it did: Edit In's copies,
/// an export's files or contact sheet, a Trash report, or the rows of an import. The command answers with that instead of an error, so
/// a runner of several commands counts the step as failed, and an MCP tool that runs one marks its result as an error,
/// as for a failed save of any other command.
fn result_not_saved(result: &serde_json::Value) -> bool {
    let did = result["copies"].is_array()
        || result["files"].is_array()
        || result["pages"].is_u64()
        || result["imported"].is_array()
        || result["erased"].as_u64().is_some_and(|n| n > 0)
        || result["sidecarsLost"].is_array()
        || result["undone"].is_string()
        || result["redone"].is_string();
    did && result["notSaved"].is_string()
}

/// Whether an export's result lists a photo that failed (`{photo, file, error}` in `files`) beside the files it wrote.
fn result_left_photos_out(result: &serde_json::Value) -> bool {
    result["files"].as_array().is_some_and(|files| files.iter().any(|f| f["file"].is_string() && f["error"].is_string()))
}

/// Whether Edit In or Open Original says in its result that the editor didn't open a file (`failed`, as a text), or Edit
/// In that a photo got no copy (`notMade`). They answer with the copies or files that are there: an error would invite a
/// retry that makes or opens them again. (The `failed` of other results is a list, and says nothing here.)
fn result_not_opened(result: &serde_json::Value) -> bool {
    (result["copies"].is_array() || result["opened"].is_array()) && result["failed"].is_string()
        || result["copies"].is_array() && result["notMade"].as_array().is_some_and(|photos| !photos.is_empty())
}

/// Whether a command that answered with a result still counts as failed for a runner of several commands: the library
/// couldn't be saved, an export left photos out, Edit In made no copy of a photo, or the editor of Edit In or Open
/// Original didn't open a file. (Photos Open Original skips, such as demo photos and missing files, don't count.)
pub fn result_failed(result: &serde_json::Value) -> bool {
    result_not_saved(result) || result_left_photos_out(result) || result_not_opened(result)
}

/// Default control-channel address of the desktop app (`lightcraft --control 7980`).
pub const DEFAULT_ADDR: &str = "127.0.0.1:7980";

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod automation_roots_tests;
#[cfg(test)]
mod tests;

/// Held by tests that start a child process (a copy of the test binary) and by tests that run a
/// loopback socket server, so the two never overlap. On Windows the child can inherit a socket the
/// server just accepted; when the child exits, Windows closes its copy abortively and the test's
/// connection is reset ("An existing connection was forcibly closed"), which failed the
/// `backend` reply tests whenever they ran alongside a child-process test.
#[cfg(test)]
pub(crate) fn serial_sockets_and_children() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
