//! The TLS read path against a local rustls server (never the internet): a stream that ends without a TLS
//! close_notify is an error, never a clean end, however the end shows up; a truncated HTTPS body is fetched again
//! from the same mirror (issue #5184, follow-up to #3719).

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use super::*;

// TEST DATA ONLY, not a secret: a throwaway CA and a server certificate for IP 127.0.0.1 it signed (P-256, valid from
// 2026-01-01 so a clock that runs a little behind still accepts them, until 2126-12-01), and that server
// certificate's PKCS#8 key, each as base64 DER. They were made once for these tests; nothing outside this module
// trusts the CA.
const TEST_CA_DER: &str = "\
MIIBhjCCAS2gAwIBAgIBATAKBggqhkjOPQQDAjAqMSgwJgYDVQQDDB9MaWdodENyYWZ0IHRlc3QgQ0EgKHRlc3RzIG9ubHkpMCAXDTI2MDEw
MTAwMDAwMFoYDzIxMjYxMjAxMDAwMDAwWjAqMSgwJgYDVQQDDB9MaWdodENyYWZ0IHRlc3QgQ0EgKHRlc3RzIG9ubHkpMFkwEwYHKoZIzj0C
AQYIKoZIzj0DAQcDQgAE4K5KWuR4dhyh9RNGFw14XICy3Wpk2/biNFl15Okk94M3xwDzbUzf18GneBDOV1GGD8bRAKioN8qVpFLbM2S7hqNC
MEAwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAgQwHQYDVR0OBBYEFPlonWf7Sfg3SZ7FBg7grrhAPE5IMAoGCCqGSM49BAMCA0cA
MEQCID4AMqO9WrQsOu/ctpFhFp1CEKuaZRmv0ls/1x57DxR9AiBLxEXDKyXxQlxmBWkV9HtDg3EGz/Z3+EoamSErCZzoZg==
";
const TEST_SERVER_CERT_DER: &str = "\
MIIBuDCCAV2gAwIBAgIBAjAKBggqhkjOPQQDAjAqMSgwJgYDVQQDDB9MaWdodENyYWZ0IHRlc3QgQ0EgKHRlc3RzIG9ubHkpMCAXDTI2MDEw
MTAwMDAwMFoYDzIxMjYxMjAxMDAwMDAwWjAUMRIwEAYDVQQDDAkxMjcuMC4wLjEwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAATAvMHv5SJo
lB0qZun4dZZkXi6xzkCeRWLvz73Tq6YnVv0Chob6xFLc4Eb1fSCQY3/77NQUoWv/uLqM+jZUGZyeo4GHMIGEMAwGA1UdEwEB/wQCMAAwDgYD
VR0PAQH/BAQDAgeAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMA8GA1UdEQQIMAaHBH8AAAEwHQYDVR0OBBYEFFtRLW5Uq/pJl2+M1lzLwcIGbzlt
MB8GA1UdIwQYMBaAFPlonWf7Sfg3SZ7FBg7grrhAPE5IMAoGCCqGSM49BAMCA0kAMEYCIQC6TCl8wtowJ4SN2zlspCi7lg0mVi8koqiw6hVg
xIQMoQIhAN7cwrTCXoljurI9+D6aS7ynQKrwZaMrJ8G0XTkAfY5K
";
const TEST_SERVER_KEY_DER: &str = "\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgUtdPuyD+Hp1Su/MvbJB5Y0X/mKrsN5fef5cklssuBeChRANCAATAvMHv5SJo
lB0qZun4dZZkXi6xzkCeRWLvz73Tq6YnVv0Chob6xFLc4Eb1fSCQY3/77NQUoWv/uLqM+jZUGZye
";

/// The bytes of base64 text (standard alphabet, `=` padding, line breaks ignored): the test data above.
fn base64(text: &str) -> Vec<u8> {
    let sextet = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("not base64: {c}"),
    };
    let digits: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').map(sextet).collect();
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, d)| n | (u32::from(*d) << (18 - 6 * i)));
        out.extend_from_slice(&n.to_be_bytes()[1..chunk.len()]);
    }
    out
}

/// While alive, the client on this thread trusts the test CA in place of the public roots; dropping it puts them back,
/// so the override never outlives the test, even on a runner that reuses threads.
#[must_use]
struct TrustTestCa;

impl Drop for TrustTestCa {
    fn drop(&mut self) {
        TEST_ROOTS.with(|r| *r.borrow_mut() = None);
    }
}

/// Trust the test CA on this thread (the client side of every test here runs on the test's own thread) until the
/// returned guard is dropped.
fn trust_test_ca() -> TrustTestCa {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(base64(TEST_CA_DER))).unwrap();
    TEST_ROOTS.with(|r| *r.borrow_mut() = Some(roots));
    TrustTestCa
}

fn server_config() -> Arc<rustls::ServerConfig> {
    let cert = CertificateDer::from(base64(TEST_SERVER_CERT_DER));
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(base64(TEST_SERVER_KEY_DER)));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    Arc::new(config)
}

/// How the server ends its side of the connection.
#[derive(Clone, Copy)]
enum End {
    /// close_notify, then the TCP close: the client knows it has everything.
    CloseNotify,
    /// Only the TCP close, as an attacker on the path who cuts the stream would leave it.
    Cut,
}

fn finish(mut tls: rustls::StreamOwned<rustls::ServerConnection, TcpStream>, end: End) {
    if let End::CloseNotify = end {
        tls.conn.send_close_notify();
    }
    let _ = tls.flush();
    let _ = tls.sock.shutdown(Shutdown::Both);
}

/// How long a test server waits for a connection, and for each read or write on one it accepted.
const SERVER_WAIT: Duration = Duration::from_secs(5);

/// Accept one connection within `SERVER_WAIT`, or `None` when none comes (so the server thread can return and release
/// the listener). The listener is polled non-blocking, because a plain `accept` has no limit; the accepted socket is
/// set back to blocking (some platforms inherit the listener's mode) with a read and a write timeout.
fn accept_within_limit(l: &TcpListener) -> Option<TcpStream> {
    l.set_nonblocking(true).unwrap();
    let give_up = Instant::now() + SERVER_WAIT;
    loop {
        match l.accept() {
            Ok((sock, _)) => {
                sock.set_nonblocking(false).unwrap();
                sock.set_read_timeout(Some(SERVER_WAIT)).unwrap();
                sock.set_write_timeout(Some(SERVER_WAIT)).unwrap();
                return Some(sock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < give_up => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return None,
            Err(e) => panic!("accept: {e}"),
        }
    }
}

/// Accept one TLS connection on 127.0.0.1, send `data` (the handshake first) and end it with `end`. Returns the URL and
/// the server thread's handle, which the test joins; the thread panics when no connection comes in time.
fn serve_once(data: &'static [u8], end: End) -> (String, std::thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/x", l.local_addr().unwrap());
    let config = server_config();
    let server = std::thread::spawn(move || {
        let sock = accept_within_limit(&l).expect("no connection reached the test server in time");
        let mut tls = rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), sock);
        tls.write_all(data).unwrap();
        finish(tls, end);
    });
    (url, server)
}

fn limits(cancel: &AtomicBool) -> Limits<'_> {
    Limits { connect: Duration::from_secs(5), stall: Duration::from_secs(5), cancel, deadline: None }
}

/// Everything the stream yields up to its end: the bytes, and how it ended (`Ok` for a clean end).
fn read_to_end(stream: &mut Stream, limits: &Limits) -> (Vec<u8>, Result<(), HttpError>) {
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf, limits) {
            Ok(0) => return (got, Ok(())),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => return (got, Err(e)),
        }
    }
}

const HELLO: &[u8] = b"hello over tls";

/// The socket reaching its end while no plaintext is buffered (`read_tls` returns 0) is a truncation without a
/// close_notify, and a clean end with one.
#[test]
fn a_tcp_close_without_close_notify_is_an_error_not_the_end() {
    let _roots = trust_test_ca();
    let cancel = AtomicBool::new(false);
    let limits = limits(&cancel);
    for (end, clean) in [(End::CloseNotify, true), (End::Cut, false)] {
        let (url, server) = serve_once(HELLO, end);
        let url = Url::parse(&url).unwrap();
        let mut stream = Stream::connect(&url, &limits).unwrap();
        let (got, ended) = read_to_end(&mut stream, &limits);
        assert_eq!(got, HELLO, "the data before the end arrives either way");
        if clean {
            assert_eq!(ended, Ok(()), "a close_notify is a clean end");
        } else {
            assert!(matches!(ended, Err(HttpError::Protocol(_))), "a cut is not a clean end: {ended:?}");
        }
        server.join().expect("the test server thread panicked");
    }
}

/// rustls having already seen the socket's end when the plaintext runs out (it reports `UnexpectedEof`) is a
/// truncation too.
#[test]
fn an_unexpected_eof_from_rustls_is_an_error_not_the_end() {
    let _roots = trust_test_ca();
    let cancel = AtomicBool::new(false);
    let limits = limits(&cancel);
    for (end, clean) in [(End::CloseNotify, true), (End::Cut, false)] {
        let (url, server) = serve_once(HELLO, end);
        let url = Url::parse(&url).unwrap();
        let mut stream = Stream::connect(&url, &limits).unwrap();
        // take in every TLS record up to the socket's end before any plaintext is read
        // (bounded, so a server that never closes fails the test instead of hanging it)
        let Stream::Tls(conn, sock) = &mut stream else { panic!("an https URL makes a TLS stream") };
        let give_up = Instant::now() + limits.stall;
        loop {
            match conn.read_tls(sock) {
                Ok(0) => break,
                Ok(_) => {
                    conn.process_new_packets().unwrap();
                }
                Err(e) if is_timeout(&e) => assert!(Instant::now() < give_up, "the server never closed the socket"),
                Err(e) => panic!("{e}"),
            }
        }
        let (got, ended) = read_to_end(&mut stream, &limits);
        assert_eq!(got, HELLO, "the buffered data comes first either way");
        if clean {
            assert_eq!(ended, Ok(()), "a close_notify is a clean end");
        } else {
            assert!(matches!(ended, Err(HttpError::Protocol(_))), "a cut is not a clean end: {ended:?}");
        }
        server.join().expect("the test server thread panicked");
    }
}

/// A read-to-close HTTPS body cut short (no Content-Length, so only the missing close_notify shows it) is not kept as
/// the file: the download tries the same mirror again and gets it whole.
#[test]
fn a_truncated_https_body_is_fetched_again_from_the_same_mirror() {
    let _roots = trust_test_ca();
    let body: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let served = Arc::new(body.clone());
    let hits = Arc::new(AtomicUsize::new(0));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let mirror = format!("https://{}/m", l.local_addr().unwrap());
    let (config, h) = (server_config(), hits.clone());
    // exactly two connections: the cut answer and the whole one; a missing second one ends the thread after the wait
    let server = std::thread::spawn(move || {
        for n in 0..2 {
            let Some(sock) = accept_within_limit(&l) else { return };
            h.fetch_add(1, Ordering::SeqCst);
            let mut tls = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), sock);
            // the request, up to its empty line
            let mut r = BufReader::new(&mut tls);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                line.clear();
            }
            // the first answer stops halfway, the next is whole
            let (part, end) = if n == 0 { (&served[..served.len() / 2], End::Cut) } else { (&served[..], End::CloseNotify) };
            tls.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").unwrap();
            tls.write_all(part).unwrap();
            finish(tls, end);
        }
    });
    let dir = std::env::temp_dir().join(format!("lc-fetch-tls-truncated-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // unpinned: neither a size nor a hash would catch the short file afterwards
    let file = crate::FileSpec { name: "model.bin", size: None, sha256: None, max: body.len() as u64 };
    let opts = crate::Options {
        connect_timeout: Duration::from_secs(5),
        stall_timeout: Duration::from_secs(5),
        attempts: 3,
        token_env: None,
        ..crate::Options::default()
    };
    let r = crate::download(&[file], &[mirror], &dir, &opts, &AtomicBool::new(false), &mut |_| {});
    // joined whether or not the download worked; the download result and the file are asserted before this result
    let served_ok = server.join();
    let kept = std::fs::read(dir.join("model.bin"));
    let _ = std::fs::remove_dir_all(&dir);
    r.unwrap();
    assert_eq!(kept.unwrap(), body, "the whole file is kept, not the truncated one");
    assert!(hits.load(Ordering::SeqCst) > 1, "the truncated answer was tried again on the same mirror");
    served_ok.expect("the test server thread panicked");
}
