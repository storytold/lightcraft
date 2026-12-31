//! The client against a local HTTP server (`std::net::TcpListener`; never the internet): the paths
//! it builds, the headers and bodies it sends, how it reads paging and errors, and what it refuses.
//! Tests may unwrap and index (clippy.toml).
//!
//! A real-server round trip lives here too, but only when `IMMICH_TEST_URL` + `IMMICH_TEST_KEY`
//! name one; CI never has them.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use crate::api::{Client, Limits, SearchQuery, validate_base_url};
use crate::error::Error;
use lightcraft_fetch::http::HttpError;

pub struct Captured {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Captured {
    fn header(&self, name: &str) -> String {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    /// A `Location` header, for redirect replies.
    pub location: Option<String>,
    /// Send the body with `Transfer-Encoding: chunked` (no announced length), in small pieces.
    pub chunked: bool,
}

pub fn json(status: u16, body: &str) -> Reply {
    Reply { status, content_type: "application/json", body: body.to_string(), location: None, chunked: false }
}

/// A chunked answer: the client sees no `Content-Length`, so caps are exercised while streaming.
pub fn chunked(status: u16, content_type: &'static str, body: &str) -> Reply {
    Reply { status, content_type, body: body.to_string(), location: None, chunked: true }
}

/// A redirect answer pointing at `location`.
pub fn redirect(status: u16, location: &str) -> Reply {
    Reply { status, content_type: "text/plain", body: String::new(), location: Some(location.to_string()), chunked: false }
}

/// Serve `replies`, one per connection, and capture what arrived. The thread exits after that many
/// connections, so the join at the end of a test cannot hang.
pub fn start(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Captured>>>, std::thread::JoinHandle<()>) {
    serve_on(TcpListener::bind("127.0.0.1:0").unwrap(), replies)
}

/// Like [`start`], on a listener the test bound itself (so it knows the host and port before
/// building the replies — e.g. a redirect that must point at the same host but another port).
pub fn serve_on(listener: TcpListener, replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Captured>>>, std::thread::JoinHandle<()>) {
    let base = format!("http://{}", listener.local_addr().unwrap());
    let total = replies.len();
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let seen: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
    let (q, s) = (queue.clone(), seen.clone());
    let handle = std::thread::spawn(move || {
        let mut done = 0;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            if let Some(c) = read_request(&mut stream) {
                let reply = q.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                // captured before the reply is written: the client cannot finish the call
                // before the capture is visible to the test
                s.lock().unwrap_or_else(|e| e.into_inner()).push(c);
                if let Some(r) = reply {
                    write_reply(&mut stream, &r);
                }
            }
            done += 1;
            if done >= total {
                break;
            }
        }
    });
    (base, seen, handle)
}

fn read_request(stream: &mut TcpStream) -> Option<Captured> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let head_len = buf.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&buf[..head_len]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))).collect();
    let declared = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = buf[head_len..].to_vec();
    while body.len() < declared {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Captured { method, path, headers, body })
}

fn write_reply(stream: &mut TcpStream, r: &Reply) {
    let location = r.location.as_ref().map(|l| format!("Location: {l}\r\n")).unwrap_or_default();
    if r.chunked {
        let _ = write!(
            stream,
            "HTTP/1.1 {} X\r\nContent-Type: {}\r\n{location}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            r.status, r.content_type
        );
        // Small pieces: a cap must be enforced while the body streams, not from an announced length.
        for piece in r.body.as_bytes().chunks(7) {
            let _ = write!(stream, "{:X}\r\n", piece.len());
            let _ = stream.write_all(piece);
            let _ = stream.write_all(b"\r\n");
        }
        let _ = stream.write_all(b"0\r\n\r\n");
    } else {
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 {} X\r\nContent-Type: {}\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                r.status,
                r.content_type,
                r.body.len(),
                r.body
            )
            .as_bytes(),
        );
    }
    let _ = stream.flush();
}

/// Serve one raw response, for framing a `Reply` cannot express (bad headers, no length at all).
fn serve_raw(response: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let _ = read_request(&mut stream);
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });
    (base, handle)
}

/// Serve `first` bytes, then hold the connection open until the test releases it. A client that
/// only enforces a cap at EOF cannot pass a test using this: no EOF arrives until after the call.
fn serve_until_released(response: Vec<u8>, first: usize) -> (String, std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (release, wait) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let _ = read_request(&mut stream);
            let (head, tail) = response.split_at(first);
            let _ = stream.write_all(head);
            let _ = stream.flush();
            if wait.recv().is_ok() {
                let _ = stream.write_all(tail);
                let _ = stream.flush();
            }
        }
    });
    (base, release, handle)
}

/// A response with neither `Content-Length` nor chunked framing: the body ends at EOF.
fn close_delimited(content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n").into_bytes();
    response.extend_from_slice(body);
    response
}

fn take(seen: &Arc<Mutex<Vec<Captured>>>) -> Vec<Captured> {
    std::mem::take(&mut *seen.lock().unwrap_or_else(|e| e.into_inner()))
}

fn limits(max_download: u64) -> Limits {
    Limits { max_download, ..Limits::default() }
}

#[test]
fn the_mock_sends_the_response_body_exactly_once() {
    let body = r#"{"res":"pong"}"#;
    let (base, _seen, h) = start(vec![json(200, body)]);
    let addr = base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(b"GET /api/server/ping HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    h.join().unwrap();
    let text = String::from_utf8_lossy(&raw);
    let sent = text.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or_default();
    assert_eq!(sent, body, "Content-Length is one copy, so the wire must carry one copy too: {text}");
}

#[test]
fn paths_come_from_the_url_the_user_typed() {
    for (suffix, want) in [
        ("", "/api/server/ping"),
        ("/", "/api/server/ping"),
        ("/api", "/api/server/ping"),
        ("/immich", "/immich/api/server/ping"),
        ("/photos/", "/photos/api/server/ping"),
    ] {
        let (base, seen, h) = start(vec![json(200, r#"{"res":"pong"}"#)]);
        let client = Client::new(&format!("{base}{suffix}"), "k", Limits::default()).unwrap();
        assert_eq!(client.ping().unwrap(), "pong", "typed {base}{suffix}");
        let got = take(&seen);
        h.join().unwrap();
        assert_eq!(got.first().unwrap().path, want, "typed {base}{suffix}");
    }
}

#[test]
fn the_key_goes_in_a_header_and_never_in_the_debug() {
    let (base, seen, h) = start(vec![json(200, r#"{"res":"pong"}"#)]);
    let client = Client::new(&base, "s3cr3t-key", Limits::default()).unwrap();
    client.ping().unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.first().unwrap().header("x-api-key"), "s3cr3t-key");
    let d = format!("{client:?}");
    assert!(d.contains("[redacted]") && !d.contains("s3cr3t-key"), "{d}");
}

#[test]
fn a_version_answers_and_a_pong_is_a_string() {
    let (base, _seen, h) = start(vec![json(200, r#"{"res":"pong"}"#), json(200, r#"{"major":3,"minor":2,"patch":0,"externally_visible":true}"#)]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    assert_eq!(client.ping().unwrap(), "pong");
    assert_eq!(client.version().unwrap().to_string(), "3.2.0");
    h.join().unwrap();
}

#[test]
fn a_same_host_redirect_is_followed_with_the_key() {
    // a reverse proxy answers 308 and points somewhere else on the same host
    let (base, seen, h) = start(vec![redirect(308, "/immich/api/server/ping"), json(200, r#"{"res":"pong"}"#)]);
    let client = Client::new(&base, "s3cr3t", Limits::default()).unwrap();
    assert_eq!(client.ping().unwrap(), "pong", "the redirect is followed to the answer");
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.len(), 2, "two connections: the redirect, then the target");
    assert_eq!(got[0].path, "/api/server/ping");
    assert_eq!(got[1].path, "/immich/api/server/ping");
    assert_eq!(got[1].header("x-api-key"), "s3cr3t", "the key travels to the same host");
}

#[test]
fn a_redirect_to_another_host_is_refused() {
    // the key must never travel to a host the user did not name, or be echoed in the refusal when
    // a proxy reflects it in the Location header
    let key = "s3cr3t";
    let location = format!("https://elsewhere.example/api/server/ping?key={key}");
    let (base, seen, h) = start(vec![redirect(302, &location)]);
    let client = Client::new(&base, key, Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("different scheme, host or port") && e.contains("elsewhere.example"), "{e}");
    assert!(!e.contains(key) && e.contains("[redacted]"), "{e}");
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.len(), 1, "nothing was sent to the other host");
}

#[test]
fn a_303_redirect_is_followed_as_a_bodyless_get() {
    // RFC 9110 §15.4.4: a 303 asks every method to become a GET; repeating the POST with its body
    // at the target would fail a GET-only endpoint (a proxy answering the search)
    let (base, seen, h) = start(vec![redirect(303, "/immich/api/search/metadata"), json(200, r#"{"assets":[]}"#)]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    client.search(&SearchQuery::default()).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].method, "POST");
    assert_eq!(got[1].method, "GET", "the redirect becomes a GET");
    assert_eq!(got[1].path, "/immich/api/search/metadata");
    assert!(got[1].body.is_empty(), "no body follows a 303");
}

#[test]
fn a_base_url_with_a_query_is_refused_before_anything_is_sent() {
    // a query on the base would land mid-path on every endpoint (`/api?source=desktop/api/…`)
    let e = Client::new("http://127.0.0.1:8080/api?source=desktop", "k", Limits::default()).unwrap_err();
    assert!(e.to_string().contains("must not include a query"), "{e}");
    // the settings command shares this validation, so it cannot save an address Client rejects
    let e = validate_base_url("http://127.0.0.1:8080/api?source=desktop").unwrap_err();
    assert!(e.to_string().contains("must not include a query"), "{e}");
    assert!(validate_base_url("http://127.0.0.1:8080/immich").is_ok(), "a reverse-proxied path prefix is a valid address");
}

#[test]
fn a_server_error_that_reflects_the_key_is_redacted() {
    // a debug server (or proxy) can echo the key back in an error body
    let (base, _seen, h) = start(vec![json(500, r#"{"message":"bad key 7f7d-5a5a-2c2c"}"#)]);
    let client = Client::new(&base, "7f7d-5a5a-2c2c", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(!e.contains("7f7d-5a5a-2c2c"), "{e}");
    assert!(e.contains("[redacted]"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_tls_protocol_failure_does_not_get_certificate_advice() {
    let e = Error::from(HttpError::Tls("received fatal alert: HandshakeFailure".into())).to_string();
    assert!(e.contains("received fatal alert: HandshakeFailure"), "{e}");
    assert!(!e.contains("certificate"), "{e}");
}

#[test]
fn a_tls_certificate_failure_explains_the_bundled_roots() {
    let e = Error::from(HttpError::TlsCertificate("invalid peer certificate: UnknownIssuer".into())).to_string();
    assert!(e.contains("invalid peer certificate: UnknownIssuer"), "{e}");
    assert!(e.contains("built-in webpki root certificates"), "{e}");
}

#[test]
fn a_response_head_that_reflects_the_key_is_redacted() {
    // Header parsing fails before a response exists; its error quotes the bad value.
    let key = "s3cr3t-key";
    let response = format!("HTTP/1.1 500 X\r\nContent-Length: {key}\r\nConnection: close\r\n\r\n").into_bytes();
    let (base, h) = serve_raw(response);
    let client = Client::new(&base, key, Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(!e.contains(key), "{e}");
    assert!(e.contains("[redacted]"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_json_error_that_decodes_to_the_key_is_redacted() {
    // JSON escapes are decoded after the raw body was redacted; the decoded message needs the
    // same protection before it reaches dialog state or logs.
    let (base, _seen, h) = start(vec![json(500, r#"{"message":"rejected \u006bey"}"#)]);
    let client = Client::new(&base, "key", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(!e.contains("rejected key"), "{e}");
    assert!(e.contains("rejected [redacted]"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_json_answer_of_the_wrong_type_does_not_quote_the_key() {
    let (base, _seen, h) = start(vec![json(200, r#"{"major":"s3cr3t-key"}"#)]);
    let client = Client::new(&base, "s3cr3t-key", Limits::default()).unwrap();
    let e = client.version().unwrap_err().to_string();
    assert!(!e.contains("s3cr3t-key") && e.contains("[redacted]"), "{e}");
    h.join().unwrap();
}

#[test]
fn album_assets_uses_the_metadata_search() {
    // `GET /albums/{id}/assets` is gone in 3.x; the album's page comes from the search
    let (base, seen, h) = start(vec![json(
        200,
        r#"{"assets":{"total":2,"count":2,"items":[{"id":"a1","checksum":"beef","originalFileName":"IMG_1.HEIC"},{"id":"b2","checksum":"cafe","originalFileName":"IMG_2.HEIC"}],"nextPage":null}}"#,
    )]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let assets = client.album_assets("alb1").unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(assets.len(), 2);
    assert_eq!(got.first().unwrap().method, "POST");
    assert_eq!(got.first().unwrap().path, "/api/search/metadata", "the album's assets come from the search");
    let sent: serde_json::Value = serde_json::from_slice(&got.first().unwrap().body).unwrap();
    assert_eq!(sent["albumIds"][0], "alb1");
}

#[test]
fn album_assets_refuses_a_repeated_full_page() {
    let items: Vec<_> = (0..1000).map(|i| serde_json::json!({"id": format!("a{i}"), "checksum": "beef", "originalFileName": "IMG.HEIC"})).collect();
    let body = serde_json::json!({"assets": {"total": 1000, "count": 1000, "items": items, "nextPage": null}}).to_string();
    let (base, _seen, h) = start(vec![json(200, &body), json(200, &body)]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let e = client.album_assets("alb1").unwrap_err().to_string();
    h.join().unwrap();
    assert!(e.contains("repeated"), "{e}");
}

#[test]
fn a_redirect_to_another_scheme_or_port_is_refused() {
    // the base mock listens on http; a hop to another scheme or another port must not carry the key
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hp = format!("{}", listener.local_addr().unwrap());
    let (base, seen, h) = serve_on(listener, vec![redirect(302, &format!("https://{hp}/api/server/ping"))]);
    let client = Client::new(&base, "s3cr3t", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("different scheme, host or port"), "scheme: {e}");
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.len(), 1, "scheme: nothing was sent to the other origin");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hp = format!("{}", listener.local_addr().unwrap());
    let port = hp.rsplit_once(':').unwrap().1.parse::<u16>().unwrap();
    let other = format!("127.0.0.1:{}", port.wrapping_add(1));
    let (base, seen, h) = serve_on(listener, vec![redirect(302, &format!("http://{other}/api/server/ping"))]);
    let client = Client::new(&base, "s3cr3t", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("different scheme, host or port"), "port: {e}");
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(got.len(), 1, "port: nothing was sent to the other origin");
}

#[test]
fn a_redirect_loop_stops() {
    // the client gives up after MAX_REDIRECTS follows: five connections, five replies
    let (base, _seen, h) = start(vec![redirect(308, "/api/server/ping"); 5]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("keeps redirecting"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_redirect_without_a_location_says_so() {
    let (base, _seen, h) = start(vec![Reply { status: 308, content_type: "text/plain", body: String::new(), location: None, chunked: false }]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("redirect without a Location"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_search_sends_our_filters_and_reads_camelcase_assets() {
    // the first answer is the current servers' page object, the second a bare array (older ones)
    let (base, seen, h) = start(vec![
        json(
            200,
            r#"{"assets":{"total":1,"count":1,"items":[{"id":"a1","checksum":"beef","originalFileName":"IMG_1.HEIC","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":true,"rating":4,"newThing":{"x":1}}],"nextPage":null}}"#,
        ),
        json(200, r#"{"assets":[{"id":"a1","checksum":"beef","originalFileName":"IMG_1.HEIC","isFavorite":false}],"count":1}"#),
    ]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let q = SearchQuery { album_ids: vec!["alb".into()], is_favorite: Some(true), page: 2, page_size: 1, ..Default::default() };
    let page = client.search(&q).unwrap();
    let got = take(&seen);
    let sent: serde_json::Value = serde_json::from_slice(&got.first().unwrap().body).unwrap();
    // the search DTO is the body itself — a `query` wrapper is silently ignored by the server
    assert!(sent.get("query").is_none(), "{sent}");
    assert_eq!(sent["albumIds"][0], "alb");
    assert_eq!(sent["isFavorite"], true);
    assert_eq!(sent["page"], 2);
    assert_eq!(sent["size"], 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items.first().unwrap().original_file_name, "IMG_1.HEIC");
    assert!(page.items.first().unwrap().is_favorite);
    assert_eq!(page.items.first().unwrap().checksum, "beef");
    assert!(page.maybe_more, "a full page asks for the next one");
    let short = client.search(&SearchQuery { page_size: 100, ..Default::default() }).unwrap();
    assert!(!short.maybe_more, "a short page means the end");
    assert_eq!(short.page, 1);
    assert_eq!(short.items.first().unwrap().file_created_at, None, "the bare-array answer is read too");
    h.join().unwrap();
}

#[test]
fn a_next_page_cursor_means_more_pages() {
    // a current server says there is another page even when the page came back short
    let (base, _seen, h) = start(vec![json(
        200,
        r#"{"assets":{"total":9,"count":1,"items":[{"id":"a1","checksum":"beef","originalFileName":"IMG_1.HEIC"}],"nextPage":3}}"#,
    )]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let page = client.search(&SearchQuery { page_size: 60, ..Default::default() }).unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.maybe_more, "the server says a page follows");
    h.join().unwrap();
}

#[test]
fn search_errors_map_like_other_calls() {
    let (base, _seen, h) = start(vec![
        json(500, r#"{"message":"search is wedged"}"#),
        json(401, r#"{"message":"Invalid API key"}"#),
        json(404, "nothing here"),
        Reply { status: 200, content_type: "application/json", body: "this is not json".into(), location: None, chunked: false },
    ]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    assert_eq!(client.search(&SearchQuery::default()).unwrap_err(), Error::Api { status: 500, message: "search is wedged".into() });
    assert_eq!(client.search(&SearchQuery::default()).unwrap_err(), Error::Unauthorized);
    assert!(matches!(client.search(&SearchQuery::default()).unwrap_err(), Error::NotFound(_)));
    assert!(matches!(client.search(&SearchQuery::default()).unwrap_err(), Error::Api { status: 0, .. }));
    h.join().unwrap();
}

#[test]
fn album_assets_follows_a_short_page_that_has_a_next_cursor() {
    // Immich can answer a short page with a nextPage cursor: the album is not finished.
    let (base, seen, h) = start(vec![
        json(200, r#"{"assets":{"total":2,"count":1,"items":[{"id":"a1","checksum":"beef","originalFileName":"IMG_1.HEIC"}],"nextPage":2}}"#),
        json(200, r#"{"assets":{"total":2,"count":1,"items":[{"id":"b2","checksum":"cafe","originalFileName":"IMG_2.HEIC"}],"nextPage":null}}"#),
    ]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let assets = client.album_assets("alb1").unwrap();
    let got = take(&seen);
    assert_eq!(assets.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["a1", "b2"]);
    h.join().unwrap();
    assert_eq!(got.len(), 2, "the short first page is not the end");
    let sent: serde_json::Value = serde_json::from_slice(&got[1].body).unwrap();
    assert_eq!(sent["page"], 2);
}

fn album_page(ids: &[&str], next_page: Option<u32>) -> String {
    let items: Vec<_> = ids.iter().map(|id| serde_json::json!({"id": id, "checksum": "beef", "originalFileName": "IMG.HEIC"})).collect();
    serde_json::json!({"assets": {"total": 99, "count": items.len(), "items": items, "nextPage": next_page}}).to_string()
}

#[test]
fn album_assets_stops_at_the_page_budget() {
    // Distinct short pages with a cursor can go on forever; the aggregate page cap stops them.
    let (base, _seen, h) = start(vec![json(200, &album_page(&["a1"], Some(2))), json(200, &album_page(&["a2"], Some(3)))]);
    let client = Client::new(&base, "k", Limits { max_album_pages: 2, ..Limits::default() }).unwrap();
    let e = client.album_assets("alb1").unwrap_err();
    h.join().unwrap();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(e.to_string().contains("page"), "{e}");
}

#[test]
fn album_assets_stops_at_the_asset_budget() {
    let (base, _seen, h) = start(vec![json(200, &album_page(&["a1", "a2"], Some(2))), json(200, &album_page(&["a3", "a4"], None))]);
    let client = Client::new(&base, "k", Limits { max_album_assets: 3, ..Limits::default() }).unwrap();
    let e = client.album_assets("alb1").unwrap_err();
    h.join().unwrap();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(e.to_string().contains("asset"), "{e}");
}

#[test]
fn album_assets_stops_at_the_retained_byte_budget() {
    let (base, _seen, h) = start(vec![json(200, &album_page(&["a1"], None))]);
    let client = Client::new(&base, "k", Limits { max_album_bytes: 1, ..Limits::default() }).unwrap();
    let e = client.album_assets("alb1").unwrap_err();
    h.join().unwrap();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(e.to_string().contains("byte"), "{e}");
}

#[test]
fn server_errors_become_actionable_errors() {
    let (base, _seen, h) = start(vec![
        json(500, r#"{"message":"machine learning is wedged"}"#),
        json(401, r#"{"message":"Invalid API key"}"#),
        json(404, "nothing here"),
        Reply { status: 200, content_type: "application/json", body: "this is not json".into(), location: None, chunked: false },
        Reply {
            status: 503,
            content_type: "text/html",
            body: "<html><body><h1>502 Bad Gateway</h1></body></html>".into(),
            location: None,
            chunked: false,
        },
    ]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let e = client.ping().unwrap_err();
    assert_eq!(e, Error::Api { status: 500, message: "machine learning is wedged".into() });
    assert_eq!(client.ping().unwrap_err(), Error::Unauthorized);
    assert!(matches!(client.album_assets("nope").unwrap_err(), Error::NotFound(_)));
    assert!(matches!(client.ping().unwrap_err(), Error::Api { status: 0, .. }));
    let e = client.ping().unwrap_err();
    match &e {
        Error::Api { status: 503, message } => assert!(!message.contains('<'), "{message}"),
        other => panic!("expected a 503, got {other:?}"),
    }
    h.join().unwrap();
}

#[test]
fn an_array_of_immich_error_messages_is_joined() {
    // Immich's validation errors put a list in `message`, not a single string.
    let (base, _seen, h) =
        start(vec![json(400, r#"{"message":["email must be an email","password is too short"],"error":"Bad Request","statusCode":400}"#)]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    assert_eq!(client.ping().unwrap_err(), Error::Api { status: 400, message: "email must be an email; password is too short".into() });
    h.join().unwrap();
}

#[test]
fn an_unreadable_error_body_reports_the_read_failure() {
    // A chunked error body over max_json cannot be read; the reason must not be swallowed.
    let (base, _seen, h) = start(vec![chunked(500, "application/json", &"x".repeat(4000))]);
    let client = Client::new(&base, "k", Limits { max_json: 100, ..Limits::default() }).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("larger than the limit"), "{e}");
    assert!(!e.contains("gave no explanation"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_truncated_error_body_reports_the_read_failure() {
    // The announced length never arrives: the body read fails, and that is what the user hears.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let h = std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let _ = read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 500 X\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"message\":\"short\"}",
            );
            let _ = stream.flush();
        }
    });
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("closed before the end"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_read_failure_that_reflects_the_key_is_redacted() {
    // The bytes that fail to parse (here a chunk size) come from the server too.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let h = std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let _ = read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 500 X\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\ns3cr3t-key\r\n",
            );
            let _ = stream.flush();
        }
    });
    let client = Client::new(&base, "s3cr3t-key", Limits::default()).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(!e.contains("s3cr3t-key"), "{e}");
    assert!(e.contains("[redacted]"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_download_over_the_cap_is_refused_before_it_runs() {
    let (base, _seen, h) = start(vec![json(200, &"x".repeat(4000))]);
    let client = Client::new(&base, "k", limits(100)).unwrap();
    let mut sink = Vec::new();
    let e = client.download_original("a1", &mut sink, |_, _| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(sink.is_empty());
    h.join().unwrap();
}

#[test]
fn a_chunked_download_over_the_cap_is_stopped_mid_stream() {
    // No Content-Length: the cap has to hold while the body streams.
    let (base, _seen, h) = start(vec![chunked(200, "application/octet-stream", &"x".repeat(4000))]);
    let client = Client::new(&base, "k", limits(100)).unwrap();
    let mut sink = Vec::new();
    let e = client.download_original("a1", &mut sink, |_, _| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(!sink.is_empty() && sink.len() <= 100, "only bytes under the cap were written: {}", sink.len());
    h.join().unwrap();
}

#[test]
fn a_chunked_json_answer_over_the_read_limit_is_refused() {
    // read_all's cap applies to a body with no announced length too.
    let body = format!(r#"{{"res":"{}"}}"#, "x".repeat(4000));
    let (base, _seen, h) = start(vec![chunked(200, "application/json", &body)]);
    let client = Client::new(&base, "k", Limits { max_json: 100, ..Limits::default() }).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("larger than the limit"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_close_delimited_json_answer_over_the_read_limit_is_refused() {
    let body = format!(r#"{{"res":"{}"}}"#, "x".repeat(4000));
    let (base, h) = serve_raw(close_delimited("application/json", body.as_bytes()));
    let client = Client::new(&base, "k", Limits { max_json: 100, ..Limits::default() }).unwrap();
    let e = client.ping().unwrap_err().to_string();
    assert!(e.contains("larger than the limit"), "{e}");
    h.join().unwrap();
}

#[test]
fn a_close_delimited_download_over_the_cap_is_stopped_mid_stream() {
    let body = vec![b'x'; 4000];
    let response = close_delimited("application/octet-stream", &body);
    let first = response.len() - body.len() + 150;
    let (base, release, h) = serve_until_released(response, first);
    let client = Client::new(&base, "k", Limits { stall: std::time::Duration::from_millis(500), ..limits(100) }).unwrap();
    let mut sink = Vec::new();
    let e = client.download_original("a1", &mut sink, |_, _| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(sink.len() <= 100, "only bytes under the cap were written: {}", sink.len());
    release.send(()).unwrap();
    h.join().unwrap();
}

#[test]
fn a_close_delimited_thumbnail_over_the_cap_is_stopped_mid_stream() {
    let body = vec![b'j'; 4000];
    let response = close_delimited("image/jpeg", &body);
    let first = response.len() - body.len() + 150;
    let (base, release, h) = serve_until_released(response, first);
    let client = Client::new(&base, "k", Limits { stall: std::time::Duration::from_millis(500), max_thumb: 100, ..Limits::default() }).unwrap();
    let mut sink = Vec::new();
    let e = client.thumbnail("a1", "preview", &mut sink, |_| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(sink.len() <= 100, "only bytes under the cap were written: {}", sink.len());
    release.send(()).unwrap();
    h.join().unwrap();
}

#[test]
fn a_download_reports_progress_and_returns_its_bytes() {
    let (base, _seen, h) = start(vec![json(200, &"y".repeat(300_000))]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let mut sink = Vec::new();
    let mut last = 0;
    let n = client.download_original("a1", &mut sink, |done, _total| last = done).unwrap();
    assert_eq!(n, 300_000);
    assert_eq!(sink.len(), 300_000);
    assert_eq!(last, 300_000);
    h.join().unwrap();
}

#[test]
fn an_unusable_configuration_is_an_error_not_a_panic() {
    assert!(Client::new("ftp://example.com", "k", Limits::default()).is_err());
    assert!(Client::new("http://example.com", "", Limits::default()).is_err());
    assert!(Client::new("http://example.com", "bad\nkey", Limits::default()).is_err());
    // a host that is not listening is an error, and it comes back
    let client = Client::new("http://127.0.0.1:1", "k", Limits::default()).unwrap();
    assert!(matches!(client.ping(), Err(Error::Transport(_))));
}

#[test]
fn the_extra_filters_travel_in_the_search_body() {
    let (base, seen, h) = start(vec![json(200, r#"{"assets":[]}"#)]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let q = SearchQuery {
        rating: Some(4),
        checksum: Some("abcd".into()),
        created_after: Some("2026-01-01T00:00:00.000Z".into()),
        created_before: Some("2026-02-01T00:00:00.000Z".into()),
        asset_type: Some("IMAGE".into()),
        page_size: 20,
        ..Default::default()
    };
    client.search(&q).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&got.first().unwrap().body).unwrap();
    assert_eq!(sent["rating"], 4);
    assert_eq!(sent["checksum"], "abcd");
    // the photo-date range maps to fileCreatedAt, not the upload timestamp
    assert_eq!(sent["takenAfter"], "2026-01-01T00:00:00.000Z");
    assert_eq!(sent["takenBefore"], "2026-02-01T00:00:00.000Z");
    assert!(sent.get("createdAfter").is_none() && sent.get("createdBefore").is_none(), "{sent}");
    assert_eq!(sent["type"], "IMAGE");
    // the import sizes its byte progress from EXIF, so the search must ask for it
    assert_eq!(sent["withExif"], true, "{sent}");
}

#[test]
fn an_asset_meta_and_a_thumbnail_use_the_asset_endpoints() {
    let (base, seen, h) = start(vec![
        json(200, r#"{"id":"a1","checksum":"beef","originalFileName":"IMG_2.HEIC","rating":3,"isFavorite":true}"#),
        Reply { status: 200, content_type: "image/jpeg", body: "j".repeat(1000), location: None, chunked: false },
    ]);
    let client = Client::new(&base, "k", Limits::default()).unwrap();
    let a = client.asset("a1").unwrap();
    assert_eq!(a.original_file_name, "IMG_2.HEIC");
    assert_eq!(a.rating, Some(3));
    let mut sink = Vec::new();
    let n = client.thumbnail("a 1", "preview", &mut sink, |_| {}).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!((n, sink.len()), (1000, 1000));
    assert_eq!(got.first().unwrap().path, "/api/assets/a1");
    assert_eq!(got.get(1).unwrap().path, "/api/assets/a%201/thumbnail?size=preview");
}

#[test]
fn a_thumbnail_over_the_cap_is_refused() {
    let (base, _seen, h) = start(vec![Reply { status: 200, content_type: "image/jpeg", body: "j".repeat(5000), location: None, chunked: false }]);
    let client = Client::new(&base, "k", Limits { max_thumb: 100, ..Limits::default() }).unwrap();
    let mut sink = Vec::new();
    let e = client.thumbnail("a1", "preview", &mut sink, |_| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    h.join().unwrap();
}

#[test]
fn a_chunked_thumbnail_over_the_cap_is_stopped_mid_stream() {
    let (base, _seen, h) = start(vec![chunked(200, "image/jpeg", &"j".repeat(4000))]);
    let client = Client::new(&base, "k", Limits { max_thumb: 100, ..Limits::default() }).unwrap();
    let mut sink = Vec::new();
    let e = client.thumbnail("a1", "preview", &mut sink, |_| {}).unwrap_err();
    assert!(matches!(e, Error::Limit(_)), "{e:?}");
    assert!(!sink.is_empty() && sink.len() <= 100, "only bytes under the cap were written: {}", sink.len());
    h.join().unwrap();
}

#[test]
fn a_dot_or_dotdot_id_is_refused_without_a_request() {
    // an id of `.` or `..` would step out of the API path on the server: it must be refused
    // before anything is sent (the base is bogus; the refusal happens before any connect)
    for id in [".", ".."] {
        let client = Client::new("http://127.0.0.1:1", "k", Limits::default()).unwrap();
        let e = client.asset(id).unwrap_err().to_string();
        assert!(e.contains("not a valid id"), "{id}: {e}");
    }
}

#[test]
fn only_http_beyond_localhost_sends_the_key_unencrypted() {
    for (address, unencrypted) in [
        ("http://photos.lan:2283", true),
        ("HTTP://192.168.1.4/immich", true),
        ("http://localhost.example", true),
        ("https://photos.lan:2283", false),
        ("http://localhost:2283", false),
        ("http://localhost.:2283", false),
        ("http://127.0.0.1:2283", false),
        ("http://[::1]:2283", false),
        ("http://", false),
        ("photos.lan", false),
    ] {
        assert_eq!(crate::sends_key_unencrypted(address), unencrypted, "{address}");
    }
}

#[test]
fn a_real_server_round_trip_when_one_is_configured() {
    let (Ok(url), Ok(key)) = (std::env::var("IMMICH_TEST_URL"), std::env::var("IMMICH_TEST_KEY")) else {
        lightcraft_testkit::skip!(Input, "IMMICH_TEST_URL/IMMICH_TEST_KEY not set: the live round trip");
        return;
    };
    let client = Client::new(&url, &key, Limits::default()).unwrap();
    let v = client.version().unwrap();
    assert!(v.major >= 1, "unexpected server version {v}");
    let albums = client.albums().unwrap();
    // read-only: one album's page, when there is an album to read
    if let Some(first) = albums.first() {
        let _ = client.album_assets(&first.id).unwrap();
    }
    eprintln!("live server {v} answered: {} albums", albums.len());
}
