//! A real Storage Craft server for tests. `STORAGE_CRAFT_REPO` names a storytold/storagecraft checkout where `npm ci`
//! has run. Without it, tests that need a server skip.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use lightcraft_storage::{Options, RemoteFile};
use serde_json::{Value, json};

pub(crate) struct Server {
    process: Child,
    pub(crate) origin: String,
}

impl Server {
    pub(crate) fn start(versioning: bool) -> Option<Self> {
        let Some(repository) = std::env::var_os("STORAGE_CRAFT_REPO") else {
            eprintln!("skipped: STORAGE_CRAFT_REPO is not set");
            return None;
        };
        let script = Path::new(&repository).join("sdk/rust/tests/storage-fixture.mjs");
        let mut process = Command::new("node")
            .arg(script)
            .env("STORAGE_SDK_FIXTURE_SECRET", "A".repeat(43))
            .env("STORAGE_SDK_FIXTURE_VERSIONING", versioning.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut origin = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut origin).unwrap();
        Some(Self { process, origin: origin.trim().into() })
    }

    /// Calls the API as the signed-in person's browser.
    pub(crate) fn browser(&self, method: &str, path: &str, body: &Value) -> Value {
        let (status, body) = send(self.origin.strip_prefix("http://").unwrap(), method, path, &self.origin, &body.to_string());
        assert!((200..300).contains(&status), "{method} {path}: {status} {body}");
        serde_json::from_str(&body).unwrap_or_default()
    }

    /// Answers a consent page, choosing `files` when it asks for them.
    pub(crate) fn approve(&self, page: &str, files: &[&RemoteFile]) {
        let page = url::Url::parse(page).unwrap();
        let mut decision: Value = page.query_pairs().map(|(key, value)| (key.into_owned(), json!(value))).collect::<serde_json::Map<_, _>>().into();
        decision["approve"] = json!(true);
        if !files.is_empty() {
            decision["files"] = files.iter().map(|file| json!({ "id": file.id, "versionId": file.version })).collect();
        }
        let answer = self.browser("POST", "/v1/app/consent", &decision);
        let redirect = url::Url::parse(answer["redirect"].as_str().unwrap()).unwrap();
        let target = format!("{}?{}", redirect.path(), redirect.query().unwrap());
        let host = format!("127.0.0.1:{}", redirect.port().unwrap());
        // Anything else that reaches the listener must not end the wait.
        assert_eq!(send(&host, "GET", &format!("{}?state=wrong&code=wrong", redirect.path()), "", "").0, 400);
        assert_eq!(send(&host, "GET", &target, "", "").0, 200);
    }

    pub(crate) fn options(&self, app: &str, folder: &Path) -> Options {
        Options {
            origin: self.origin.clone(),
            app: app.into(),
            callback: "/storage/callback".into(),
            folder: folder.join(app),
            page: Default::default(),
        }
    }

    pub(crate) fn versions(&self, file: &str) -> Vec<Value> {
        self.browser("GET", &format!("/v1/items/{file}/versions"), &Value::Null)["items"].as_array().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}

pub(crate) fn send(host: &str, method: &str, path: &str, origin: &str, body: &str) -> (u16, String) {
    let mut socket = TcpStream::connect(host).unwrap();
    let body = if body == "null" { "" } else { body };
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    // The fixture may answer in chunks; the JSON is the longest line.
    let body = body.split("\r\n").max_by_key(|line| line.len()).unwrap_or_default();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), body.into())
}
