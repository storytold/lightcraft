//! `cargo xtask web`: build `apps/lightcraft-web` for wasm32 and bundle it with `wasm-bindgen`
//! into `<target>/web-site/` (index.html + worker.js + lightcraft_web.js + lightcraft_web_bg.wasm),
//! with gzip and brotli precompressed copies (`*.gz`, `*.br`) next to each file.
//! `--serve [port]` then serves that folder with a tiny static HTTP server (std only) that sends
//! the cross-origin isolation headers (COOP/COEP) and the precompressed files when the browser
//! accepts them.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{cargo, metadata, root, run as step};

const TARGET: &str = "wasm32-unknown-unknown";
/// Cargo profile for the optimized (`--dev` off) browser build; see `[profile.web]` in `Cargo.toml`.
const WEB_PROFILE: &str = "web";
/// Directory under `<target>` that receives the bundle. It must **not** be a Cargo profile name:
/// cross-compiling with `--target wasm32-unknown-unknown` makes Cargo write the selected profile's
/// *host* artifacts (build scripts, proc-macros, `deps/`, `build/`, `.fingerprint/`) to
/// `<target>/<profile>/`, and `packaging/web/package.sh` zips the whole bundle directory (issue #793).
const SITE_DIR: &str = "web-site";
const CHINESE_FONT_FILE: &str = "lightcraft_zh_hans.otf";
const CHINESE_FONT_LICENSE_FILE: &str = "OFL-noto-sans-cjk-sc.txt";

/// Files copied from `apps/lightcraft-web/` into the bundle as they are.
const STATIC_FILES: [&str; 2] = ["index.html", "worker.js"];

/// Bundle files that get precompressed copies.
const COMPRESSED: [&str; 4] = ["index.html", "worker.js", "lightcraft_web.js", "lightcraft_web_bg.wasm"];

/// The Noto face is shipped beside the WASM rather than embedded in it: hosts such as Cloudflare
/// Pages cap individual files at 25 MiB, while the complete site can contain larger assets.
fn chinese_font_in_manifest(manifest: &str) -> Result<Option<(String, String)>, String> {
    let faces = craft_fonts_build::parse_manifest(manifest).map_err(|e| e.to_string())?;
    Ok(faces
        .into_iter()
        .find(|face| face.family == "Noto Sans CJK SC" && face.style == "Regular" && !face.licence_file.is_empty())
        .map(|face| (face.file, face.licence_file)))
}

fn copy_chinese_font(out: &Path) -> Result<bool, String> {
    // A previous font-enabled build must not leave an unlicensed/stale asset in a font-free one.
    for name in [CHINESE_FONT_FILE, CHINESE_FONT_LICENSE_FILE, "lightcraft_zh_hans.otf.gz", "lightcraft_zh_hans.otf.br"] {
        let path = out.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    let Some(dir) = std::env::var_os("CRAFT_FONTS_DIR") else {
        if std::env::var_os("CRAFT_FONTS_REQUIRED").is_some() {
            return Err("CRAFT_FONTS_REQUIRED is set but CRAFT_FONTS_DIR is missing".into());
        }
        return Ok(false);
    };
    let dir = PathBuf::from(dir);
    let dir = if dir.is_absolute() { dir } else { root().join(dir) };
    let manifest_path = dir.join("fonts/manifest.txt");
    let manifest = std::fs::read_to_string(&manifest_path).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let (font, licence) =
        chinese_font_in_manifest(&manifest)?.ok_or_else(|| format!("{}: Noto Sans CJK SC Regular is missing", manifest_path.display()))?;
    let licence = dir.join(licence);
    let licence_target = out.join(CHINESE_FONT_LICENSE_FILE);
    std::fs::copy(&licence, &licence_target).map_err(|e| format!("{} → {}: {e}", licence.display(), licence_target.display()))?;
    let source = dir.join(font);
    let target = out.join(CHINESE_FONT_FILE);
    std::fs::copy(&source, &target).map_err(|e| format!("{} → {}: {e}", source.display(), target.display()))?;
    println!("web Chinese font: {} → {}", source.display(), target.display());
    Ok(true)
}

/// Return the `fonts/`-relative path of a manifest entry, rejecting roots, prefixes, `.` and `..`.
fn served_rel(entry: &str) -> Result<PathBuf, String> {
    let rel = entry.strip_prefix("fonts/").ok_or_else(|| format!("{entry}: expected path under fonts/"))?;
    let path = Path::new(rel);
    if rel.is_empty() || path.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err(format!("{entry}: path must be relative and stay under fonts/"));
    }
    Ok(path.to_path_buf())
}

/// Resolve a manifest-listed file inside `canonical_root`. When `required` is false, a missing
/// file returns `Ok(None)` so optional checkouts can skip it with a warning.
fn resolve_served_file(dir: &Path, canonical_root: &Path, entry: &str, required: bool) -> Result<Option<PathBuf>, String> {
    let src = match std::fs::canonicalize(dir.join(entry)) {
        Ok(src) => src,
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{entry}: {e}")),
    };
    if !src.starts_with(canonical_root) || !src.is_file() {
        return Err(format!("{entry}: not a file inside {}", canonical_root.display()));
    }
    Ok(Some(src))
}

/// Check each component before descending, including dangling links. Staging removes the
/// entire ui tree before creating any manifest-derived directories.
fn validate_font_output(out: &Path) -> Result<(), String> {
    for path in [out.to_owned(), out.join("fonts"), out.join("fonts/ui")] {
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        #[cfg(windows)]
        let redirected = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT, including junctions
        };
        #[cfg(not(windows))]
        let redirected = metadata.is_symlink();
        if redirected || !metadata.is_dir() {
            return Err(format!("{}: expected a plain directory for web font output", path.display()));
        }
    }
    Ok(())
}

/// Copy non-embedded craft-fonts faces into `<out>/fonts/ui/<rel>` (matching `Embed::serve` in
/// `crates/engine/build.rs`), publishing each licence file as `.txt`.
fn copy_served_fonts(out: &Path) -> Result<usize, String> {
    validate_font_output(out)?;
    let served_dir = out.join("fonts/ui");
    match std::fs::remove_dir_all(&served_dir) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(format!("{}: {e}", served_dir.display())),
    }
    let Some(dir) = std::env::var_os("CRAFT_FONTS_DIR").filter(|d| !d.is_empty()) else {
        return Ok(0);
    };
    let required = std::env::var_os("CRAFT_FONTS_REQUIRED").is_some();
    let dir = PathBuf::from(dir);
    let dir = if dir.is_absolute() { dir } else { root().join(dir) };
    copy_served_fonts_from(&dir, &served_dir, required)
}

fn copy_served_fonts_from(dir: &Path, served_dir: &Path, required: bool) -> Result<usize, String> {
    let manifest_path = dir.join("fonts/manifest.txt");
    let manifest = std::fs::read_to_string(&manifest_path).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let canonical_root = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut copied = 0usize;
    for face in craft_fonts_build::parse_manifest(&manifest).map_err(|e| format!("{}: {e}", manifest_path.display()))? {
        if !served_fonts::select(&face, Some(dir), required) {
            continue;
        }
        let (family, style) = (&face.family, &face.style);
        let (file, licence) = (face.file.as_str(), face.licence_file.as_str());
        let rel = served_rel(file)?;
        let lic_rel = served_rel(licence)?;
        let Some(src) = resolve_served_file(dir, &canonical_root, file, required)? else {
            eprintln!("warning: web build skips {family} {style}: missing {file} in {}", dir.display());
            continue;
        };
        let Some(lic_src) = resolve_served_file(dir, &canonical_root, licence, required)? else {
            eprintln!("warning: web build skips {family} {style}: missing {licence} in {}", dir.display());
            continue;
        };
        let dest = served_dir.join(&rel);
        let parent = dest.parent().ok_or_else(|| format!("{}: no parent directory", dest.display()))?;
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        std::fs::copy(&src, &dest).map_err(|e| format!("{} → {}: {e}", src.display(), dest.display()))?;
        let lic_dest = served_dir.join(&lic_rel).with_extension("txt");
        if let Some(lic_parent) = lic_dest.parent() {
            std::fs::create_dir_all(lic_parent).map_err(|e| format!("{}: {e}", lic_parent.display()))?;
        }
        std::fs::copy(&lic_src, &lic_dest).map_err(|e| format!("{} → {}: {e}", lic_src.display(), lic_dest.display()))?;
        copied += 1;
    }
    if copied > 0 {
        println!("web served fonts: copied {copied} face(s) into {}", served_dir.display());
    }
    Ok(copied)
}

/// The `wasm-bindgen` version pinned in Cargo.lock (the CLI must match it exactly).
fn locked_bindgen_version() -> Result<String, String> {
    let lock = std::fs::read_to_string(root().join("Cargo.lock")).map_err(|e| format!("Cargo.lock: {e}"))?;
    let mut lines = lock.lines();
    while let Some(l) = lines.next() {
        if l.trim() == "name = \"wasm-bindgen\""
            && let Some(v) = lines.next().and_then(|v| v.trim().strip_prefix("version = \""))
        {
            return Ok(v.trim_end_matches('"').to_string());
        }
    }
    Err("wasm-bindgen not found in Cargo.lock".into())
}

fn check_bindgen(want: &str) -> Result<(), String> {
    let hint = format!("install it with:\n    cargo install wasm-bindgen-cli --version {want} --locked");
    let out = Command::new("wasm-bindgen").arg("--version").output().map_err(|_| format!("`wasm-bindgen` CLI not found; {hint}"))?;
    let have = String::from_utf8_lossy(&out.stdout);
    let have = have.split_whitespace().nth(1).unwrap_or("?");
    if have != want {
        return Err(format!("wasm-bindgen CLI is {have} but Cargo.lock has {want}; {hint}"));
    }
    Ok(())
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let dev = args.contains(&"--dev");
    let serve = args.iter().position(|a| *a == "--serve").map(|i| args.get(i + 1).and_then(|p| p.parse::<u16>().ok()).unwrap_or(8080));

    let want = locked_bindgen_version()?;
    check_bindgen(&want)?;
    let meta = metadata()?;
    let target_dir = PathBuf::from(meta["target_directory"].as_str().ok_or("cargo metadata: no target_directory")?);
    let profile = if dev { "dev" } else { WEB_PROFILE };

    let mut c = cargo();
    c.args(["build", "-p", "lightcraft-web", "--lib", "--target", TARGET, "--profile", profile]);
    step(c, &format!("cargo build -p lightcraft-web --target {TARGET} --profile {profile}"))?;

    let wasm = target_dir.join(TARGET).join(if dev { "debug" } else { profile }).join("lightcraft_web.wasm");
    let out = target_dir.join(SITE_DIR);
    validate_font_output(&out)?;
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut b = Command::new("wasm-bindgen");
    b.arg(&wasm).args(["--target", "web", "--no-typescript", "--out-name", "lightcraft_web", "--out-dir"]).arg(&out);
    if dev {
        b.arg("--debug");
    }
    step(b, &format!("wasm-bindgen {} → {}", wasm.display(), out.display()))?;

    // optional size pass when binaryen is installed
    let bg = out.join("lightcraft_web_bg.wasm");
    if !dev && Command::new("wasm-opt").arg("--version").output().is_ok() {
        let mut o = Command::new("wasm-opt");
        o.args(["-O2", "--enable-bulk-memory", "--enable-nontrapping-float-to-int", "--enable-sign-ext", "--enable-mutable-globals"])
            .arg(&bg)
            .arg("-o")
            .arg(&bg);
        if step(o, "wasm-opt -O2").is_err() {
            eprintln!("(wasm-opt failed; keeping the unoptimized module)");
        }
    }
    for f in STATIC_FILES {
        std::fs::copy(root().join("apps/lightcraft-web").join(f), out.join(f)).map_err(|e| format!("copy {f}: {e}"))?;
    }
    let chinese_font = copy_chinese_font(&out)?;
    copy_served_fonts(&out)?;

    // precompressed copies (skipped for --dev: they'd only slow the edit loop down)
    println!("\n{:<26} {:>12} {:>12} {:>12}", "file", "bytes", "gzip -9", "brotli -11");
    for f in COMPRESSED.into_iter().chain(chinese_font.then_some(CHINESE_FONT_FILE)) {
        let p = out.join(f);
        let raw = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let (gz, br) = if dev {
            for ext in ["gz", "br"] {
                let _ = std::fs::remove_file(out.join(format!("{f}.{ext}")));
            }
            (None, None)
        } else {
            let gz = gzip(&raw)?;
            let br = brotli(&raw)?;
            std::fs::write(out.join(format!("{f}.gz")), &gz).map_err(|e| format!("{f}.gz: {e}"))?;
            std::fs::write(out.join(format!("{f}.br")), &br).map_err(|e| format!("{f}.br: {e}"))?;
            (Some(gz.len()), Some(br.len()))
        };
        let show = |n: Option<usize>| n.map_or("-".to_string(), |n| n.to_string());
        println!("{f:<26} {:>12} {:>12} {:>12}", raw.len(), show(gz), show(br));
    }
    let size = std::fs::metadata(&bg).map(|m| m.len()).unwrap_or(0);
    println!("\nweb build ready: {} ({:.1} MB wasm)", out.display(), size as f64 / 1e6);

    match serve {
        Some(port) => serve_dir(&out, port),
        None => {
            println!("serve it with `cargo xtask web --serve` (or any static HTTP server; see docs/web.md) and open http://127.0.0.1:8080/");
            Ok(())
        }
    }
}

fn gzip(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    e.write_all(data).and_then(|_| e.finish()).map_err(|e| format!("gzip: {e}"))
}

fn brotli(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let params = ::brotli::enc::BrotliEncoderParams { quality: 11, lgwin: 24, ..Default::default() };
    ::brotli::BrotliCompress(&mut &data[..], &mut out, &params).map_err(|e| format!("brotli: {e}"))?;
    Ok(out)
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "otf" => "font/otf",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Response headers every file gets. `Cross-Origin-Opener-Policy: same-origin` +
/// `Cross-Origin-Embedder-Policy: require-corp` make the page cross-origin isolated
/// (`crossOriginIsolated == true`): required for `SharedArrayBuffer` (a wasm-threads build) and
/// for full-resolution `performance.now()`. The current worker design (separate wasm instances)
/// works without them; they are sent so the dev server matches the recommended deployment.
pub const ISOLATION_HEADERS: [(&str, &str); 3] = [
    ("Cross-Origin-Opener-Policy", "same-origin"),
    ("Cross-Origin-Embedder-Policy", "require-corp"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

/// Pick the precompressed variant to send: (`Content-Encoding`, file suffix).
fn negotiate(accept_encoding: &str, has: impl Fn(&str) -> bool) -> Option<(&'static str, &'static str)> {
    let accepts = |enc: &str| accept_encoding.split(',').any(|e| e.split(';').next().is_some_and(|n| n.trim().eq_ignore_ascii_case(enc)));
    [("br", ".br"), ("gzip", ".gz")].into_iter().find(|(enc, suffix)| accepts(enc) && has(suffix))
}

/// Serve `dir` on 127.0.0.1:`port` (GET/HEAD only, no directory listing). Blocks.
fn serve_dir(dir: &Path, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))?;
    println!("serving {} at http://127.0.0.1:{port}/  (Ctrl+C to stop)", dir.display());
    // at most this many connections at once, each given a few seconds to send its request: idle sockets can't pile up threads
    static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    const MAX_OPEN: usize = 64;
    const IDLE: std::time::Duration = std::time::Duration::from_secs(10);
    for stream in listener.incoming().flatten() {
        if OPEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) >= MAX_OPEN {
            OPEN.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            continue;
        }
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(IDLE));
            let _ = stream.set_write_timeout(Some(IDLE));
            if let Err(e) = handle(stream, &dir) {
                eprintln!("http: {e}");
            }
            OPEN.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        });
    }
    Ok(())
}

/// Whether a request path names a file inside the site folder: relative, made of plain names
/// only (no `..`, no root, no `C:` drive or other `:`, which `Path::join` on Windows would take as
/// the whole path).
fn safe_site_path(rel: &str) -> bool {
    !rel.contains(['\\', ':']) && Path::new(rel).components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// A regular file's bytes (a symlink, folder or device under the name is refused, not read).
fn read_site_file(path: &Path) -> std::io::Result<Vec<u8>> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    std::fs::read(path)
}

fn handle(mut stream: TcpStream, dir: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut accept_encoding = String::new();
    let mut h = String::new();
    while reader.read_line(&mut h)? > 2 {
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("accept-encoding")
        {
            accept_encoding = v.trim().to_string();
        }
        h.clear();
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let file = dir.join(rel);
    let safe = safe_site_path(rel);
    let encoding = if safe { negotiate(&accept_encoding, |suffix| dir.join(format!("{rel}{suffix}")).is_file()) } else { None };
    // only a plain file of the site, read after the path check: a device or a path outside the
    // folder is never opened
    let read = match (safe, encoding) {
        (false, _) => Err(std::io::Error::other("unsafe path")),
        (true, Some((_, suffix))) => read_site_file(&dir.join(format!("{rel}{suffix}"))),
        (true, None) => read_site_file(&file),
    };
    let (status, body, ctype) = match (method, safe, read) {
        ("GET" | "HEAD", true, Ok(b)) => ("200 OK", b, mime(&file)),
        ("GET" | "HEAD", _, _) => ("404 Not Found", b"not found".to_vec(), "text/plain"),
        _ => ("405 Method Not Allowed", Vec::new(), "text/plain"),
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nVary: Accept-Encoding\r\n",
        body.len()
    );
    if status.starts_with("200")
        && let Some((enc, _)) = encoding
    {
        head.push_str(&format!("Content-Encoding: {enc}\r\n"));
    }
    for (k, v) in ISOLATION_HEADERS {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if method != "HEAD" {
        stream.write_all(&body)?;
    }
    stream.flush()
}

#[path = "../../crates/engine/served_fonts.rs"]
mod served_fonts;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn partial_checkout_advertises_only_staged_faces() {
        for missing in ["font", "licence"] {
            let base = std::env::temp_dir().join(format!("lightcraft-partial-{}-{missing}", std::process::id()));
            let dir = base.join("checkout");
            let fonts = dir.join("fonts");
            let site = base.join("site");
            let out = base.join("build");
            std::fs::create_dir_all(&fonts).unwrap();
            std::fs::create_dir_all(&out).unwrap();
            // Only file selection and URLs matter here. Use synthetic bytes with a valid checksum.
            std::fs::write(fonts.join("good.ttc"), b"font").unwrap();
            std::fs::write(fonts.join("good.txt"), b"licence").unwrap();
            let hash = crate::file_sha256(&fonts.join("good.ttc")).unwrap();
            if missing == "font" {
                std::fs::write(fonts.join("partial.txt"), b"licence").unwrap();
            } else {
                std::fs::write(fonts.join("partial.ttf"), b"font").unwrap();
            }
            std::fs::write(
                fonts.join("manifest.txt"),
                format!(
                    "Complete | Regular | fonts/good.ttc#1 | Deva | OFL-1.1 | fonts/good.txt | {hash} | x\n\
                 Partial | Regular | fonts/partial.ttf | Arab | OFL-1.1 | fonts/partial.txt | {hash} | x\n"
                ),
            )
            .unwrap();
            served_fonts::generate(Some(dir.clone()), &out, false).unwrap();
            let table = std::fs::read_to_string(out.join("craft_fonts_served.rs")).unwrap();
            assert!(table.contains("index: 1,"), "{table}");
            let urls: Vec<_> = table.split("url: \"").skip(1).map(|s| s.split('"').next().unwrap()).collect();
            assert_eq!(urls, ["fonts/ui/good.ttc"], "missing {missing}: {table}");
            assert_eq!(copy_served_fonts_from(&dir, &site.join("fonts/ui"), false).unwrap(), urls.len());
            for url in urls {
                assert!(site.join(url).is_file());
            }
            assert!(site.join("fonts/ui/good.txt").is_file());
            assert!(!site.join("fonts/ui/partial.ttf").exists());
            assert!(served_fonts::generate(Some(dir.clone()), &out, true).is_err());
            assert!(copy_served_fonts_from(&dir, &site.join("fonts/ui"), true).is_err());
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn copy_served_fonts_rejects_redirected_output_before_cleanup() {
        let base = std::env::temp_dir().join(format!("lightcraft-font-links-{}", std::process::id()));
        for component in ["site", "site/fonts", "site/fonts/ui"] {
            let link = base.join(component);
            let outside = base.join("outside");
            let sentinel = outside.join(match component {
                "site" => "fonts/ui/keep",
                "site/fonts" => "ui/keep",
                _ => "keep",
            });
            std::fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
            std::fs::write(&sentinel, b"keep").unwrap();
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            #[cfg(windows)]
            {
                // A junction needs no Developer Mode or symlink privilege.
                let status = Command::new("powershell.exe")
                    .args(["-NoProfile", "-Command", "New-Item -ItemType Junction -Path $env:LINK_PATH -Target $env:LINK_TARGET | Out-Null"])
                    .env("LINK_PATH", &link)
                    .env("LINK_TARGET", &outside)
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            let error = copy_served_fonts(&base.join("site")).unwrap_err();
            assert!(error.contains("expected a plain directory"), "{error}");
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
            assert!(std::fs::symlink_metadata(&link).is_ok());
            std::fs::remove_dir_all(&base).unwrap();
        }
    }

    #[test]
    fn served_paths_stay_inside_the_site() {
        assert!(safe_site_path("index.html") && safe_site_path("pkg/lightcraft.js"));
        for bad in ["../Cargo.toml", "a/../../x", "/etc/passwd", "C:/Windows/win.ini", "C:\\x", "a\\..\\b", "./x"] {
            assert!(!safe_site_path(bad), "{bad}");
        }
    }

    #[test]
    fn bindgen_version_is_locked() {
        let v = locked_bindgen_version().unwrap();
        assert!(v.starts_with("0.2."), "{v}");
    }

    #[test]
    fn site_dir_is_not_a_cargo_profile() {
        // Cross-compiling writes the selected profile's *host* artifacts (build scripts,
        // proc-macros, `deps/`, `build/`, `.fingerprint/`) to `<target>/<profile>/`, so the bundle
        // must not live in a profile directory or `packaging/web/package.sh` would zip them
        // (issue #793).
        let manifest = std::fs::read_to_string(root().join("Cargo.toml")).unwrap();
        let is_profile = |name: &str| {
            let header = format!("[profile.{name}]");
            manifest.lines().any(|l| l.trim() == header)
        };
        assert!(is_profile(WEB_PROFILE), "`{WEB_PROFILE}` is no longer a profile in Cargo.toml");
        assert!(!is_profile(SITE_DIR), "`{SITE_DIR}` is a Cargo profile name; pick a different bundle directory");
    }

    #[test]
    fn wasm_mime() {
        assert_eq!(mime(Path::new("a/lightcraft_web_bg.wasm")), "application/wasm");
        assert_eq!(mime(Path::new("index.html")), "text/html; charset=utf-8");
        assert_eq!(mime(Path::new("worker.js")), "text/javascript; charset=utf-8");
        assert_eq!(mime(Path::new(CHINESE_FONT_FILE)), "font/otf");
    }

    #[test]
    fn web_bundle_selects_the_chinese_face_from_the_font_manifest() {
        let manifest = "# family | style | path | scripts | licence | licence file\n\
            BIZ UDPGothic | Regular | fonts/biz.ttf | Jpan,Latn | OFL-1.1 | fonts/biz/OFL.txt | 0 | x\n\
            Noto Sans CJK SC | Regular | fonts/noto/NotoSansCJKsc-Regular.otf | Hans,Latn | OFL-1.1 | fonts/noto/OFL.txt | 0 | x\n";
        assert_eq!(chinese_font_in_manifest(manifest).unwrap(), Some(("fonts/noto/NotoSansCJKsc-Regular.otf".into(), "fonts/noto/OFL.txt".into())));
        assert_eq!(
            chinese_font_in_manifest("BIZ UDPGothic | Regular | fonts/biz.ttf | Jpan,Latn | OFL-1.1 | fonts/biz/OFL.txt | 0 | x").unwrap(),
            None
        );
    }

    #[test]
    fn copy_served_fonts_stages_non_embedded_faces_and_text_licences() {
        let base = std::env::temp_dir().join(format!("lightcraft-served-fonts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("craft-fonts");
        let deva = dir.join("fonts/noto-sans-devanagari");
        let thai = dir.join("fonts/noto-sans-thai");
        std::fs::create_dir_all(&deva).unwrap();
        std::fs::create_dir_all(&thai).unwrap();
        std::fs::write(deva.join("NotoSansDevanagari-Regular.ttf"), b"deva").unwrap();
        std::fs::write(deva.join("OFL.html"), b"licence").unwrap();
        std::fs::write(thai.join("NotoSansThai.ttf"), b"thai").unwrap();
        std::fs::write(thai.join("OFL.txt"), b"thai-lic").unwrap();
        std::fs::write(
            dir.join("fonts/manifest.txt"),
            "Noto Sans Thai | Regular | fonts/noto-sans-thai/NotoSansThai.ttf | Thai | OFL-1.1 | fonts/noto-sans-thai/OFL.txt | 0 | x\n\
             Noto Sans Devanagari | Regular | fonts/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf | Deva | OFL-1.1 | fonts/noto-sans-devanagari/OFL.html | 0 | x\n",
        )
        .unwrap();
        let out = base.join("site/fonts/ui");
        let copied = copy_served_fonts_from(&dir, &out, true).unwrap();
        assert_eq!(copied, 1);
        assert!(out.join("noto-sans-devanagari/NotoSansDevanagari-Regular.ttf").is_file());
        assert!(out.join("noto-sans-devanagari/OFL.txt").is_file());
        assert!(!out.join("noto-sans-devanagari/OFL.html").exists());
        assert!(!out.join("noto-sans-thai/NotoSansThai.ttf").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_served_fonts_skips_missing_files_when_optional_and_errors_when_required() {
        let base = std::env::temp_dir().join(format!("lightcraft-served-missing-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("craft-fonts");
        std::fs::create_dir_all(dir.join("fonts")).unwrap();
        std::fs::write(
            dir.join("fonts/manifest.txt"),
            "Noto Sans Devanagari | Regular | fonts/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf | Deva | OFL-1.1 | fonts/noto-sans-devanagari/OFL.txt | 0 | x\n",
        )
        .unwrap();
        let out = base.join("site/fonts/ui");
        assert_eq!(copy_served_fonts_from(&dir, &out, false).unwrap(), 0);
        assert!(copy_served_fonts_from(&dir, &out, true).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn served_rel_rejects_traversal_and_absolute_paths() {
        assert_eq!(
            served_rel("fonts/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf").unwrap(),
            Path::new("noto-sans-devanagari/NotoSansDevanagari-Regular.ttf")
        );
        for bad in ["fonts/", "fonts//tmp/a.ttf", "fonts/../escape.ttf", "fonts/./a.ttf", "other/a.ttf"] {
            assert!(served_rel(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn encoding_negotiation() {
        let all = |_: &str| true;
        assert_eq!(negotiate("gzip, deflate, br, zstd", all), Some(("br", ".br")));
        assert_eq!(negotiate("gzip;q=1.0", all), Some(("gzip", ".gz")));
        assert_eq!(negotiate("gzip, br", |s| s == ".gz"), Some(("gzip", ".gz")));
        assert_eq!(negotiate("", all), None);
        assert_eq!(negotiate("identity", all), None);
    }

    #[test]
    fn compressors_round_trip_sizes() {
        let data: Vec<u8> = (0..20_000u32).flat_map(|i| (i % 97).to_le_bytes()).collect();
        let gz = gzip(&data).unwrap();
        let br = brotli(&data).unwrap();
        assert!(gz.len() < data.len() / 4 && br.len() < data.len() / 4, "{} {} {}", data.len(), gz.len(), br.len());
        assert_eq!(&gz[..2], &[0x1f, 0x8b], "gzip magic");
        let mut back = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut back).unwrap();
        assert_eq!(back, data);
    }
}
