//! The downloader against a local HTTP server (std `TcpListener`; never the internet): mirror
//! fallback, redirects, resuming, chunked bodies, stalls, hash mismatches, size caps, cancel.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;

/// The served file: 300 kB of a deterministic pattern.
fn payload() -> Vec<u8> {
    (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn pinned() -> FileSpec<'static> {
    let p = payload();
    FileSpec { name: "model.bin", size: Some(p.len() as u64), sha256: Some(leak(sha_hex(&p))), max: p.len() as u64 }
}

struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
    /// `/stall` requests the server read (a retried `/good` or a connection that sent nothing is no stall).
    stalls: Arc<AtomicUsize>,
    /// `/stall` connections the server had to end itself, after `STALL_HOLD` without the client letting go.
    held_stalls: Arc<AtomicUsize>,
    /// `/stall` connections that ended, by either side.
    ended_stalls: Arc<AtomicUsize>,
}

/// Serve on 127.0.0.1; the first path segment picks the behaviour.
fn server() -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let stalls = Arc::new(AtomicUsize::new(0));
    let held_stalls = Arc::new(AtomicUsize::new(0));
    let ended_stalls = Arc::new(AtomicUsize::new(0));
    let (h, st, d, e) = (hits.clone(), stalls.clone(), held_stalls.clone(), ended_stalls.clone());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (h, st, d, e) = (h.clone(), st.clone(), d.clone(), e.clone());
            std::thread::spawn(move || handle(s, &h, &st, &d, &e));
        }
    });
    Server { base, hits, stalls, held_stalls, ended_stalls }
}

fn handle(mut s: TcpStream, hits: &AtomicUsize, stalls: &AtomicUsize, held_stalls: &AtomicUsize, ended_stalls: &AtomicUsize) {
    let n = hits.fetch_add(1, Ordering::SeqCst);
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    let mut range: Option<u64> = None;
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
        if let Some(v) = l.to_ascii_lowercase().strip_prefix("range: bytes=") {
            range = v.trim().trim_end_matches('-').parse().ok();
        }
    }
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mode = path.trim_start_matches('/').split('/').next().unwrap_or("").to_string();
    let body = payload();
    let send = |s: &mut TcpStream, status: &str, headers: &str, data: &[u8]| {
        let _ = s.write_all(format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").as_bytes());
        let _ = s.write_all(data);
    };
    match mode.as_str() {
        "missing" => send(&mut s, "404 Not Found", "Content-Length: 9\r\n", b"not found"),
        "error" => send(&mut s, "500 Oops", "Content-Length: 25\r\n", b"<html>server error</html>"),
        "redirect" => send(&mut s, "302 Found", &format!("Location: {}\r\nContent-Length: 0\r\n", path.replacen("/redirect", "/good", 1)), b""),
        "wrong" => {
            let mut b = body.clone();
            b[1000] ^= 0xff;
            send(&mut s, "200 OK", &format!("Content-Length: {}\r\n", b.len()), &b)
        }
        "toolong" => {
            // no length announced, more bytes than the file can have
            let mut b = body.clone();
            b.extend_from_slice(&[7u8; 5000]);
            send(&mut s, "200 OK", "", &b)
        }
        "signedchunk" => {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n+5\r\nhello\r\n0\r\n\r\n");
        }
        "chunked" => {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
            for c in body.chunks(70_001) {
                let _ = s.write_all(format!("{:x};ext=1\r\n", c.len()).as_bytes());
                let _ = s.write_all(c);
                let _ = s.write_all(b"\r\n");
            }
            let _ = s.write_all(b"0\r\nX-Trailer: 1\r\n\r\n");
        }
        "stall" => {
            stalls.fetch_add(1, Ordering::SeqCst);
            // half the file, then nothing until the client hangs up, or for STALL_HOLD: shorter than any
            // timeout of `Options::default()`, so a client that ignores `quick()`'s is let go by the server
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
            let _ = s.write_all(&body[..body.len() / 2]);
            let _ = s.set_read_timeout(Some(STALL_HOLD));
            match std::io::Read::read(&mut s, &mut [0u8; 1]) {
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    held_stalls.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            drop(s);
            ended_stalls.fetch_add(1, Ordering::SeqCst);
        }
        "slow" => {
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
            for c in body.chunks(1000) {
                if s.write_all(c).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        "flaky" if n.is_multiple_of(2) && range.is_none() => {
            // the first try breaks off after a third
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
            let _ = s.write_all(&body[..body.len() / 3]);
        }
        "range416" if range.is_some() => send(&mut s, "416 Range Not Satisfiable", "Content-Length: 0\r\n", b""),
        "norange" | "range416" => send(&mut s, "200 OK", &format!("Content-Length: {}\r\n", body.len()), &body),
        _ => match range {
            Some(from) if from as usize >= body.len() => send(&mut s, "416 Range Not Satisfiable", "Content-Length: 0\r\n", b""),
            Some(from) => send(
                &mut s,
                "206 Partial Content",
                &format!("Content-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\n", body.len() - 1, body.len(), body.len() - from as usize),
                &body[from as usize..],
            ),
            None => send(&mut s, "200 OK", &format!("Content-Length: {}\r\n", body.len()), &body),
        },
    }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-sam3-fetch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// How long `/stall` holds a connection the client doesn't let go of: 8 times `quick()`'s stall
/// timeout, and shorter than any timeout of `Options::default()`.
const STALL_HOLD: Duration = Duration::from_secs(5);

fn quick() -> Options {
    Options {
        connect_timeout: Duration::from_secs(2),
        stall_timeout: Duration::from_millis(600),
        attempts: 2,
        token_env: None,
        ..crate::Options::default()
    }
}

fn run(files: &[FileSpec<'_>], mirrors: &[String], dir: &Path, cancel: &AtomicBool) -> (Result<(), DownloadError>, Vec<Progress>) {
    let mut seen = Vec::new();
    let r = download(files, mirrors, dir, &quick(), cancel, &mut |p| seen.push(p.clone()));
    (r, seen)
}

#[test]
fn early_hints_are_followed_by_the_final_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/early", listener.local_addr().unwrap());
    let body = payload();
    let served = body.clone();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while request.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
            line.clear();
        }
        stream.write_all(b"HTTP/1.1 103 Early Hints\r\nLink: </style.css>; rel=preload\r\n\r\n").unwrap();
        stream.flush().unwrap();
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len()).as_bytes()).unwrap();
        stream.write_all(&served).unwrap();
    });
    let dir = tmp("early-hints");
    let (result, _) = run(&[pinned()], &[url], &dir, &AtomicBool::new(false));
    worker.join().unwrap();
    result.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), body);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn falls_back_to_the_next_mirror_and_verifies() {
    let srv = server();
    let dir = tmp("fallback");
    let mirrors = vec![
        format!("{}/missing", srv.base),
        format!("{}/error", srv.base),
        "http://127.0.0.1:1/unreachable".to_string(),
        format!("{}/redirect", srv.base),
    ];
    let (r, seen) = run(&[pinned()], &mirrors, &dir, &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    assert!(!part_path(&dir, "model.bin", "part").exists());
    let last = seen.last().unwrap();
    assert_eq!((last.done, last.total), (300_000, 300_000));
    // an error page never ends up in the file: nothing left over from the failed mirrors
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    // installed: nothing is fetched again
    let hits = srv.hits.load(Ordering::SeqCst);
    run(&[pinned()], &mirrors, &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hash_mismatch_is_deleted_and_the_next_mirror_used() {
    let srv = server();
    let dir = tmp("hash");
    let (r, _) = run(&[pinned()], &[format!("{}/wrong", srv.base)], &dir, &AtomicBool::new(false));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("SHA-256"), "{e}");
    assert!(!dir.join("model.bin").exists() && !part_path(&dir, "model.bin", "part").exists(), "a damaged file is never kept");
    run(&[pinned()], &[format!("{}/wrong", srv.base), format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resumes_partial_files_and_restarts_bad_ones() {
    let srv = server();
    let dir = tmp("resume");
    std::fs::create_dir_all(&dir).unwrap();
    // a third already there
    std::fs::write(part_path(&dir, "model.bin", "part"), &payload()[..100_000]).unwrap();
    run(&[pinned()], &[format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // a partial file with the wrong bytes: the hash fails, it's deleted, the next try starts over
    std::fs::remove_file(dir.join("model.bin")).unwrap();
    std::fs::write(part_path(&dir, "model.bin", "part"), vec![0u8; 100_000]).unwrap();
    run(&[pinned()], &[format!("{}/good", srv.base), format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // the same with one mirror, which is not to blame for what an earlier run left (another file under the same name)
    std::fs::remove_file(dir.join("model.bin")).unwrap();
    std::fs::write(part_path(&dir, "model.bin", "part"), vec![0u8; 100_000]).unwrap();
    run(&[pinned()], &[format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // a server ignoring Range: the whole file again, not appended
    std::fs::remove_file(dir.join("model.bin")).unwrap();
    std::fs::write(part_path(&dir, "model.bin", "part"), &payload()[..5]).unwrap();
    run(&[pinned()], &[format!("{}/norange", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // a connection breaking off is resumed on the same mirror
    std::fs::remove_file(dir.join("model.bin")).unwrap();
    run(&[pinned()], &[format!("{}/flaky", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file put in the destination while the download runs is kept: it is newer than the choice to download.
#[test]
fn a_file_put_there_during_the_download_is_kept() {
    let srv = server();
    let dir = tmp("meanwhile");
    std::fs::create_dir_all(&dir).unwrap();
    let place = dir.join("model.bin");
    std::fs::write(&place, b"an older one").unwrap();
    let mine = b"put here by hand, and longer than before";
    let mut once = false;
    let r = download(&[pinned()], &[format!("{}/good", srv.base)], &dir, &Options::default(), &AtomicBool::new(false), &mut |_| {
        if !std::mem::replace(&mut once, true) {
            std::fs::write(&place, mine).unwrap();
        }
    });
    assert!(matches!(&r, Err(DownloadError::Disk(e)) if e.contains("was kept")), "{r:?}");
    assert_eq!(std::fs::read(&place).unwrap(), mine);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link planted at the partial download's name is removed, never written or appended through: the file it points
/// to keeps its bytes and the download completes (issue #1502).
#[cfg(unix)]
#[test]
fn a_link_at_the_partial_name_is_never_written_through() {
    let srv = server();
    let dir = tmp("part-link");
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim.txt");
    for target_len in [10usize, 0] {
        std::fs::write(&victim, vec![b'k'; target_len.max(1)]).unwrap();
        let before = std::fs::read(&victim).unwrap();
        let _ = std::fs::remove_file(dir.join("model.bin"));
        let _ = std::fs::remove_file(part_path(&dir, "model.bin", "part"));
        std::os::unix::fs::symlink(&victim, part_path(&dir, "model.bin", "part")).unwrap();
        run(&[pinned()], &[format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), before, "the linked file is untouched");
        assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #6006: appending refuses a link even when it appears after the check, since the open itself doesn't follow one.
#[cfg(unix)]
#[test]
fn the_append_open_refuses_a_link() {
    let dir = tmp("append-link");
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    let part = part_path(&dir, "model.bin", "part");
    std::os::unix::fs::symlink(&victim, &part).unwrap();
    assert!(open_append(&part).is_err(), "a link was followed");
    std::fs::remove_file(&part).unwrap();
    std::fs::write(&part, b"abc").unwrap();
    std::io::Write::write_all(&mut open_append(&part).unwrap(), b"def").unwrap();
    assert_eq!(std::fs::read(&part).unwrap(), b"abcdef", "a plain file is appended to");
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_416_or_a_bad_complete_part_starts_over() {
    let srv = server();
    let dir = tmp("416");
    std::fs::create_dir_all(&dir).unwrap();
    // the server refuses the range: the part is dropped and the file fetched whole (no loop)
    std::fs::write(part_path(&dir, "model.bin", "part"), &payload()[..100]).unwrap();
    run(&[pinned()], &[format!("{}/range416", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // as long as the file but wrong: hash fails → deleted → downloaded again from the same mirror
    std::fs::remove_file(dir.join("model.bin")).unwrap();
    std::fs::write(part_path(&dir, "model.bin", "part"), vec![1u8; 300_000]).unwrap();
    run(&[pinned()], &[format!("{}/good", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn signed_chunk_size_is_rejected() {
    let srv = server();
    let dir = tmp("signedchunk");
    let f = FileSpec { name: "vocab.json", size: None, sha256: None, max: 1 << 20 };
    let r = run(&[f], &[format!("{}/signedchunk", srv.base)], &dir, &AtomicBool::new(false)).0;
    assert!(r.is_err(), "a chunk size of `+5` was accepted");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chunked_bodies_and_unpinned_files() {
    let srv = server();
    let dir = tmp("chunked");
    let f = FileSpec { name: "vocab.json", size: None, sha256: None, max: 1 << 20 };
    run(std::slice::from_ref(&f), &[format!("{}/chunked", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap();
    assert_eq!(std::fs::read(dir.join("vocab.json")).unwrap(), payload());
    // more than the cap: refused, nothing kept
    let small = FileSpec { max: 1000, ..f };
    let dir2 = tmp("cap");
    let e = run(&[small], &[format!("{}/good", srv.base)], &dir2, &AtomicBool::new(false)).0.unwrap_err().to_string();
    assert!(e.contains("wrong size") || e.contains("more than"), "{e}");
    assert!(!dir2.join("vocab.json").exists() && !part_path(&dir2, "vocab.json", "part").exists());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// An unpinned file is never fetched over plain HTTP from outside loopback, and a redirect
/// to one is refused before connecting; pinned files and loopback test servers keep working.
#[test]
fn unpinned_files_refuse_plain_http_outside_loopback() {
    let unpinned = || FileSpec { name: "vocab.json", size: None, sha256: None, max: 1 << 20 };
    let url = |s: &str| crate::http::Url::parse(s).unwrap();
    assert!(allows_plain_http(&unpinned(), &url("https://mirror.example/vocab.json")));
    assert!(allows_plain_http(&unpinned(), &url("http://127.0.0.1:8080/vocab.json")));
    assert!(allows_plain_http(&unpinned(), &url("http://[::1]:8080/vocab.json")));
    assert!(!allows_plain_http(&unpinned(), &url("http://mirror.example/vocab.json")));
    assert!(allows_plain_http(&pinned(), &url("http://mirror.example/model.bin")));
    let dir = tmp("unpinned-http");
    let (r, _) = run(&[unpinned()], &["http://192.0.2.1/vocab.json".to_string()], &dir, &AtomicBool::new(false));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("plain http") && e.contains("SHA-256"), "{e}");
    assert!(!dir.join("vocab.json").exists());
    let _ = std::fs::remove_dir_all(&dir);

    // a redirect from a loopback test server to another host over plain HTTP is refused too
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let worker = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut line = String::new();
        while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
            line.clear();
        }
        let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://192.0.2.1/vocab.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    });
    let dir2 = tmp("unpinned-redirect");
    let (r, _) = run(&[unpinned()], &[format!("http://127.0.0.1:{port}/redirect")], &dir2, &AtomicBool::new(false));
    worker.join().unwrap();
    let e = r.unwrap_err().to_string();
    assert!(e.contains("plain http") && e.contains("SHA-256"), "{e}");
    assert!(!dir2.join("vocab.json").exists());
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn a_server_sending_too_much_is_cut_off() {
    let srv = server();
    let dir = tmp("toolong");
    let e = run(&[pinned()], &[format!("{}/toolong", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap_err().to_string();
    assert!(e.contains("more than"), "{e}");
    assert!(!dir.join("model.bin").exists() && !part_path(&dir, "model.bin", "part").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Serve response headers and the first body bytes, then wait for the test before finishing. A client
/// that only checks its cap at EOF cannot pass: the connection remains open until after the call.
fn serve_until_released(first: Vec<u8>, rest: Vec<u8>) -> (String, std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (release, wait) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(&first);
            let _ = stream.flush();
            if wait.recv().is_ok() {
                let _ = stream.write_all(&rest);
                let _ = stream.flush();
            }
        }
    });
    (base, release, handle)
}

/// A close-delimited answer announces no length either: bytes already past the cap are refused
/// without waiting for the server to close the connection.
#[test]
fn a_close_delimited_body_over_the_limit_is_cut_off_before_eof() {
    let (base, release, server) = serve_until_released(vec![b'x'; 1500], vec![b'x'; 1500]);
    let dir = tmp("close-delimited-limit");
    let f = FileSpec { name: "vocab.json", size: None, sha256: None, max: 1000 };
    let (r, _) = run(&[f], &[base], &dir, &AtomicBool::new(false));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("more than"), "{e}");
    assert!(!dir.join("vocab.json").exists() && !part_path(&dir, "vocab.json", "part").exists());
    release.send(()).unwrap();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chunked answer announces no length: the size cap is enforced as its chunks arrive, for both
/// an unpinned file's `max` and a pinned file's exact size, and no partial file is left behind.
#[test]
fn a_chunked_body_over_the_limit_is_cut_off() {
    let srv = server();
    let specs = [
        FileSpec { name: "vocab.json", size: None, sha256: None, max: 1000 },
        FileSpec { name: "model.bin", size: Some(1000), sha256: None, max: 1000 },
    ];
    for (i, f) in specs.iter().enumerate() {
        let dir = tmp(&format!("chunked-limit-{i}"));
        let e = run(std::slice::from_ref(f), &[format!("{}/chunked", srv.base)], &dir, &AtomicBool::new(false)).0.unwrap_err().to_string();
        assert!(e.contains("more than"), "{e}");
        assert!(!dir.join(f.name).exists() && !part_path(&dir, f.name, "part").exists(), "{} left behind", f.name);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_stalled_server_times_out_and_the_next_mirror_finishes() {
    let srv = server();
    let dir = tmp("stall");
    // a connection that is no `/stall` request (as a retried `/good` would be) is not counted as a stalled one
    drop(TcpStream::connect(srv.base.trim_start_matches("http://")).unwrap());
    let (r, _) = run(&[pinned()], &[format!("{}/stall", srv.base), format!("{}/good", srv.base)], &dir, &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    // the client let go of every stalled connection itself: the server never had to end one. `stalls` is
    // read afresh on every pass, since a late handler may count its request after the download returned.
    let t = Instant::now();
    while srv.ended_stalls.load(Ordering::SeqCst) < srv.stalls.load(Ordering::SeqCst) && t.elapsed() < STALL_HOLD * 2 {
        std::thread::sleep(Duration::from_millis(10));
    }
    let (stalled, held) = (srv.stalls.load(Ordering::SeqCst), srv.held_stalls.load(Ordering::SeqCst));
    assert!(stalled > 0 && held == 0, "{stalled} stalled, {held} ended by the server");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancel_stops_quickly_and_keeps_the_part_for_later() {
    let srv = server();
    let dir = tmp("cancel");
    // timeouts only a hang reaches: this is about Cancel, not a server that seems to stall
    let patient = Options { connect_timeout: Duration::from_secs(60), stall_timeout: Duration::from_secs(60), ..quick() };
    // Cancel once the first bytes are in, while the server is still sending
    let cancel = AtomicBool::new(false);
    let r = download(&[pinned()], &[format!("{}/slow", srv.base)], &dir, &patient, &cancel, &mut |p| {
        if p.done > 0 {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    assert_eq!(r, Err(DownloadError::Cancelled));
    assert!(!dir.join("model.bin").exists());
    let kept = std::fs::metadata(part_path(&dir, "model.bin", "part")).map(|m| m.len()).unwrap_or(0);
    assert!(kept > 0 && kept < 300_000, "{kept}");
    // and the next run resumes it
    download(&[pinned()], &[format!("{}/good", srv.base)], &dir, &patient, &AtomicBool::new(false), &mut |_| ()).unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_mirrors_is_a_clear_error_and_mirror_lists_are_parsed() {
    let dir = tmp("nomirror");
    let e = run(&[pinned()], &[], &dir, &AtomicBool::new(false)).0.unwrap_err();
    assert_eq!(e, DownloadError::NoMirrors);
    assert!(e.to_string().contains("no download location"));
    let file = std::env::temp_dir().join(format!("lc-sam3-mirrors-{}.txt", std::process::id()));
    std::fs::write(&file, "# mine\nhttps://b.example/m/ # second\n\nnot a url\nhttps://a.example/x\n").unwrap();
    let defaults = ["https://c.example/d", "https://a.example/x"];
    let m = mirrors(Some("https://a.example/x/, ftp://no"), Some(&file), &defaults);
    // the environment's, then the file's, then the defaults; a repeated one is kept once
    assert_eq!(m, ["https://a.example/x", "https://b.example/m", "https://c.example/d"]);
    assert_eq!(mirrors(None, Some(Path::new("/nonexistent/mirrors.txt")), &defaults).len(), 2);
    assert!(mirrors(None, None, &[]).is_empty());
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn content_ranges() {
    assert_eq!(parse_content_range("bytes 100-299/300"), Some((100, Some(300))));
    assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
    assert_eq!(parse_content_range("bytes 9-1/300"), None);
    assert_eq!(parse_content_range("items 1-2/3"), None);
    assert_eq!(parse_content_range("bytes +100-+299/+300"), None);
    assert_eq!(parse_content_range("bytes 100-+299/300"), None);
    assert_eq!(parse_content_range("bytes 100-299/+300"), None);
    assert_eq!(parse_content_range("bytes 1-/3"), None);
}

/// A bearer token goes only to https, only to the host the download began at, and only when there is one.
#[test]
fn a_token_is_sent_only_over_https_to_the_first_host() {
    let u = |s: &str| Url::parse(s).unwrap();
    let first = u("https://huggingface.co/x/model.bin");
    assert_eq!(bearer(Some(" hf_abc \n"), &first, "huggingface.co"), Some("hf_abc"));
    // the storage host a redirect leads to, plain http, no token, an empty one
    assert_eq!(bearer(Some("hf_abc"), &u("https://cdn-lfs.example/x"), "huggingface.co"), None);
    assert_eq!(bearer(Some("hf_abc"), &u("http://huggingface.co/x"), "huggingface.co"), None);
    assert_eq!(bearer(None, &first, "huggingface.co"), None);
    assert_eq!(bearer(Some("  "), &first, "huggingface.co"), None);
    // a caller that names no variable sends nothing, whatever the environment holds
    assert!(Options::default().token_env.is_none());
}

#[test]
fn exact_url_keeps_query_and_owned_catalog_values() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/download?file=weights&sig=secret", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        assert_eq!(request.trim(), "GET /download?file=weights&sig=secret HTTP/1.1");
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").unwrap();
    });
    let name = String::from("catalog.onnx");
    let hash = sha_hex(b"abc");
    let spec = FileSpec { name: &name, size: Some(3), sha256: Some(&hash), max: 3 };
    let dir = tmp("exact");
    let mut progress = Vec::new();
    download_url(&spec, &url, &dir, &quick(), &AtomicBool::new(false), &mut |p| progress.push(p.clone())).unwrap();
    worker.join().unwrap();
    assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"abc");
    assert!(progress.iter().all(|p| !p.mirror.contains("secret")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hostile_file_specs_are_rejected_before_touching_disk() {
    let dir = tmp("invalid");
    let base = FileSpec { name: "valid.onnx", size: Some(1), sha256: None, max: 1 };
    let cancel = AtomicBool::new(false);
    for name in ["", ".hidden", "../escape", "a/b", "a\\b", "C:escape", "bad\nname", "trailing.", "CON.onnx", "a.part"] {
        let spec = FileSpec { name, ..base.clone() };
        assert!(matches!(run(&[spec], &[], &dir, &cancel).0, Err(DownloadError::Invalid(_))), "{name}");
        assert!(!dir.exists());
    }
    for spec in [
        FileSpec { max: 0, ..base.clone() },
        FileSpec { size: Some(0), ..base.clone() },
        FileSpec { size: Some(2), ..base.clone() },
        FileSpec { sha256: Some("not a SHA"), ..base.clone() },
    ] {
        assert!(matches!(run(&[spec], &[], &dir, &cancel).0, Err(DownloadError::Invalid(_))));
        assert!(!dir.exists());
    }
    let huge = FileSpec { size: Some(u64::MAX), max: u64::MAX, ..base.clone() };
    let other = FileSpec { name: "other.onnx", ..huge.clone() };
    for specs in [vec![huge, other], vec![base.clone(); 257], vec![base.clone(), base]] {
        assert!(matches!(run(&specs, &[], &dir, &cancel).0, Err(DownloadError::Invalid(_))));
        assert!(!dir.exists());
    }
}

#[test]
fn copies_from_a_local_folder_mirror_and_checks_the_hash() {
    let src = tmp("local-src");
    let dst = tmp("local-dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("model.bin"), payload()).unwrap();
    // a bare absolute path and a file:// URL are both mirrors (passed as a default, which is not split on spaces
    // or commas the way the environment's list is: the temp folder may hold either)
    let m = mirrors(None, None, &[src.to_str().unwrap()]);
    assert_eq!(m, vec![file_url(&src)]);
    let (r, prog) = run(&[pinned()], &m, &dst, &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(std::fs::read(dst.join("model.bin")).unwrap(), payload());
    assert!(prog.last().is_some_and(|p| p.done == p.total));

    // a damaged local copy is rejected and never moved into place
    let bad = tmp("local-bad");
    std::fs::create_dir_all(&bad).unwrap();
    let mut damaged = payload();
    damaged[7] ^= 1;
    std::fs::write(bad.join("model.bin"), damaged).unwrap();
    let dst2 = tmp("local-dst2");
    let (r, _) = run(&[pinned()], &[file_url(&bad)], &dst2, &AtomicBool::new(false));
    assert!(matches!(r, Err(DownloadError::AllMirrorsFailed { .. })), "{r:?}");
    assert!(!dst2.join("model.bin").exists() && !dst2.join("model.bin.part").exists());

    // a missing folder, a relative path and a directory in place of a file are errors, not panics
    let (r, _) = run(&[pinned()], &["file:///nonexistent/model-mirror".to_string()], &dst2, &AtomicBool::new(false));
    assert!(r.is_err());
    assert!(mirrors(Some("file://relative/dir"), None, &[]).is_empty());
    std::fs::create_dir_all(src.join("dir.bin")).unwrap();
    let dir_spec = FileSpec { name: "dir.bin", size: None, sha256: None, max: 10 };
    let (r, _) = run(&[dir_spec], &[file_url(&src)], &dst2, &AtomicBool::new(false));
    assert!(r.is_err());
    for d in [&src, &dst, &bad, &dst2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The `file://` URL of a local folder (its own `%` escaped, as [`mirrors`] does: the temp folder may hold one).
fn file_url(p: &Path) -> String {
    format!("file://{}", p.display().to_string().replace('%', "%25"))
}

/// A filesystem root is a usable mirror, and a file in it is found under one separator (CodeRabbit on #3010).
#[test]
fn a_root_folder_mirror_keeps_its_separator() {
    assert_eq!(keep_root("file:"), "file:///");
    assert_eq!(keep_root("file:///D:"), "file:///D:/");
    assert_eq!(keep_root("file:///models"), "file:///models");
    assert_eq!(file_url_in("file:///", "model.bin"), "file:///model.bin");
    #[cfg(unix)]
    {
        assert_eq!(mirrors(None, None, &["/"]), ["file:///"]);
        assert_eq!(local_path("file:///model.bin"), Some(PathBuf::from("/model.bin")));
    }
}

/// A file name with a literal `%20` in it is copied from a local mirror under that very name, not as a space
/// (CodeRabbit on #3010).
#[test]
fn a_local_mirror_keeps_a_file_names_percent_signs() {
    let src = tmp("local-percent-src");
    let dst = tmp("local-percent-dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("model%20.bin"), payload()).unwrap();
    let p = payload();
    let spec = FileSpec { name: "model%20.bin", size: Some(p.len() as u64), sha256: Some(leak(sha_hex(&p))), max: p.len() as u64 };
    let (r, _) = run(&[spec], &[file_url(&src)], &dst, &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(std::fs::read(dst.join("model%20.bin")).unwrap(), payload());
    for d in [&src, &dst] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A leftover `.part` that is a hard link to the local mirror's file is replaced, never truncated through: the
/// mirror's file keeps its bytes (CodeRabbit on #3010).
#[cfg(unix)]
#[test]
fn a_hard_linked_part_never_empties_the_local_source() {
    let src = tmp("local-link-src");
    let dst = tmp("local-link-dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("model.bin"), payload()).unwrap();
    std::fs::hard_link(src.join("model.bin"), dst.join("model.bin.part")).unwrap();
    let (r, _) = run(&[pinned()], &[file_url(&src)], &dst, &AtomicBool::new(false));
    r.unwrap();
    assert_eq!(std::fs::read(src.join("model.bin")).unwrap(), payload(), "the mirror's file is untouched");
    assert_eq!(std::fs::read(dst.join("model.bin")).unwrap(), payload());
    for d in [&src, &dst] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A local source whose length on reading differs from the one its metadata gave (here a /proc file, whose size
/// reads as 0: as a file rewritten after its size was checked) is not kept as a partial for the next mirror to
/// resume (CodeRabbit on #3010).
#[cfg(target_os = "linux")]
#[test]
fn a_local_copy_that_comes_out_another_length_leaves_no_partial() {
    let dst = tmp("local-changed-dst");
    std::fs::create_dir_all(&dst).unwrap();
    let part = dst.join("status.part");
    let r = copy_local(Path::new("/proc/self/status"), &part, 1 << 20, None, &AtomicBool::new(false), &mut |_, _| {});
    assert!(matches!(r, Err(Fail::NextMirror(_))), "the next mirror is tried");
    assert!(!part.exists(), "the partial is removed");
    let _ = std::fs::remove_dir_all(&dst);
}

#[test]
fn file_urls_are_percent_decoded_but_bare_paths_keep_their_percent_signs() {
    // (absolute on every platform: `/models/…` has no drive on Windows, where it is not an absolute path)
    let percent = std::env::temp_dir().join("50%20off");
    let bare = mirrors(None, None, &[percent.to_str().unwrap()]);
    assert_eq!(bare.len(), 1);
    assert_eq!(local_path(&bare[0]), Some(percent));
    let spaced = std::env::temp_dir().join("my sam3");
    assert_eq!(local_path(&format!("file://{}", spaced.to_str().unwrap().replace('%', "%25").replace(' ', "%20"))), Some(spaced));
    for hostile in ["file:///x%", "file:///x%2", "file:///x%zz", "file:///x%ff", "file:///x%0a"] {
        assert_eq!(local_path(hostile), None, "{hostile}");
    }
}

#[test]
fn names_differing_only_in_case_are_one_file() {
    let spec = |name| FileSpec { name, size: Some(1), sha256: None, max: 1 };
    assert!(super::validate_files(&[spec("Model.bin")]).is_ok());
    assert!(super::validate_files(&[spec("Model.bin"), spec("model.BIN")]).is_err());
}

/// A caller's `User-Agent` replaces the default one instead of adding a second header.
#[test]
fn a_callers_user_agent_replaces_the_default() {
    fn user_agents(headers: &[(&str, String)]) -> Vec<String> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = crate::http::Url::parse(&format!("http://{}/t", listener.local_addr().unwrap())).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut agents = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("user-agent")
                {
                    agents.push(v.trim().to_string());
                }
            }
            socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
            agents
        });
        let cancel = AtomicBool::new(false);
        let limits = crate::http::Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel: &cancel, deadline: None };
        assert_eq!(crate::http::get(&url, headers, &limits).unwrap().status, 204);
        worker.join().unwrap()
    }
    assert_eq!(user_agents(&[]), vec![format!("LightCraft/{}", env!("CARGO_PKG_VERSION"))]);
    assert_eq!(user_agents(&[("User-Agent", "LightCraft/1 (+https://example.org)".into())]), vec!["LightCraft/1 (+https://example.org)"]);
}

/// A download with its own partial name neither resumes nor touches what another download of the same file name left.
#[test]
fn a_partial_name_of_its_own_leaves_the_others_alone() {
    let srv = server();
    let dir = tmp("own-part");
    std::fs::create_dir_all(&dir).unwrap();
    let other = part_path(&dir, "model.bin", "part");
    std::fs::write(&other, vec![0u8; 100_000]).unwrap();
    let opts = Options { part: "other.part", ..quick() };
    download(&[pinned()], &[format!("{}/good", srv.base)], &dir, &opts, &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert_eq!(std::fs::read(dir.join("model.bin")).unwrap(), payload());
    assert_eq!(std::fs::read(&other).unwrap(), vec![0u8; 100_000]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file can be elsewhere under a mirror, and under another name; it arrives under its own.
#[test]
fn a_file_is_fetched_from_its_path_under_the_mirror() {
    let srv = server();
    let dir = tmp("paths");
    let opts = Options { paths: &[("weights.bin", "good/model.bin")], ..quick() };
    let file = FileSpec { name: "weights.bin", ..pinned() };
    download(&[file], std::slice::from_ref(&srv.base), &dir, &opts, &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert_eq!(std::fs::read(dir.join("weights.bin")).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cancel while the finished file is checked leaves the file in place as it was, and keeps the partial one.
#[test]
fn a_cancel_during_the_check_keeps_the_installed_file() {
    let dir = tmp("cancel-check");
    std::fs::create_dir_all(&dir).unwrap();
    let place = dir.join("model.bin");
    std::fs::write(&place, b"the installed one").unwrap();
    // (a complete partial file: nothing is fetched, only checked)
    let part = part_path(&dir, "model.bin", "part");
    std::fs::write(&part, payload()).unwrap();
    let cancel = AtomicBool::new(false);
    let r = download(&[pinned()], &["https://mirror.invalid".to_string()], &dir, &quick(), &cancel, &mut |_| cancel.store(true, Ordering::SeqCst));
    assert_eq!(r, Err(DownloadError::Cancelled));
    assert_eq!(std::fs::read(&place).unwrap(), b"the installed one");
    assert_eq!(std::fs::read(&part).unwrap(), payload());
    let _ = std::fs::remove_dir_all(&dir);
}
