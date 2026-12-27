//! Finalize URLs from the leaves up: wasm → glue → worker → page. The page also fetches
//! the wasm directly to share its compiled module with the workers.

use std::fs;
use std::path::Path;

use super::{CHINESE_FONT_FILE, CHINESE_FONT_LICENSE_FILE};

pub(super) const WASM: &str = "lightcraft_web_bg.wasm";
const GLUE: &str = "lightcraft_web.js";
const WORKER: &str = "worker.js";
const INDEX: &str = "index.html";
const ASSETS: [&str; 4] = [WASM, GLUE, WORKER, CHINESE_FONT_FILE];

fn identity(name: &str) -> &str {
    name.strip_suffix(".gz").or_else(|| name.strip_suffix(".br")).unwrap_or(name)
}

// package.sh includes the entire site. Retire only our own outputs, including pre-hash
// bundles and the precompressed variants of a previous release when switching to --dev.
fn generated(name: &str) -> bool {
    if name == CHINESE_FONT_LICENSE_FILE {
        return true;
    }
    let name = identity(name);
    if name == INDEX || ASSETS.contains(&name) {
        return true;
    }
    let Some(asset) = name.strip_prefix("asset-") else { return false };
    let Some((stem, rest)) = asset.split_once('.') else { return false };
    let Some((hash, ext)) = rest.split_once('.') else { return false };
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && ASSETS.contains(&format!("{stem}.{ext}").as_str())
}

fn outputs(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let entry = item?;
        if let Some(name) = entry.file_name().to_str().filter(|name| generated(name)) {
            if !entry.file_type()?.is_file() {
                return Err(std::io::Error::other(format!("{}: expected a plain file", entry.path().display())));
            }
            files.push(name.to_owned());
        }
    }
    Ok(files)
}

/// Generate beside the site so bindgen, rewriting and compression can fail without touching
/// the previous build. Never reuse a directory from a failed or concurrent build.
pub(super) fn rebuild<T>(out: &Path, build: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    super::validate_font_output(out)?;
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    let stage = out.with_file_name(format!(".web-site-{}-{nonce}", std::process::id()));
    fs::create_dir(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let result = build(&stage).and_then(|value| {
        publish(&stage, out, |src, dst| fs::rename(src, dst)).map_err(|e| format!("publish {}: {e}", out.display()))?;
        Ok(value)
    });
    // Only this invocation's private sibling, never the site or its parent.
    let cleanup = fs::remove_dir_all(&stage);
    let value = result?;
    cleanup.map_err(|e| format!("{}: {e}", stage.display()))?;
    Ok(value)
}

// Keep a stable lock file outside the zip and the server. Removing it could let another
// publisher lock a new file while a waiter already has the previous one open.
fn publication_file(out: &Path) -> std::io::Result<fs::File> {
    let path = out.with_added_extension("lock");
    match fs::File::create_new(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&path)?.is_file() {
                return Err(std::io::Error::other(format!("{}: expected a plain lock file", path.display())));
            }
            fs::File::open(path)
        }
        result => result,
    }
}

fn dependencies_first(files: &mut [String]) {
    files.sort_by_key(|name| identity(name) == INDEX);
}

fn publish(stage: &Path, out: &Path, mut install: impl FnMut(&Path, &Path) -> std::io::Result<()>) -> std::io::Result<()> {
    super::validate_font_output(stage).map_err(std::io::Error::other)?;
    let mut files = outputs(stage)?;
    if !files.iter().any(|name| name == INDEX) {
        return Err(std::io::Error::other("missing staged index.html"));
    }
    // Generation is independent. Serialize the live inventory through the last retirement:
    // a concurrent build can reuse a file that this one would otherwise delete.
    let lock = publication_file(out)?;
    lock.lock()?;
    super::validate_font_output(out).map_err(std::io::Error::other)?;
    fs::create_dir_all(out)?;
    let previous = outputs(out)?;
    // Install the dependencies before disturbing any previous UI fonts or page.
    dependencies_first(&mut files);
    for name in files.iter().take_while(|name| identity(name) != INDEX) {
        install(&stage.join(name), &out.join(name))?;
    }
    install_page(stage, out, &mut install)?;
    for name in previous {
        if identity(&name) != INDEX && !files.contains(&name) {
            fs::remove_file(out.join(name))?;
        }
    }
    Ok(())
}

// Keep mutable fonts and compressed pages recoverable until the final index rename. A failed
// restore must survive rebuild's unconditional stage cleanup, so use a private sibling.
fn install_page(stage: &Path, out: &Path, install: &mut impl FnMut(&Path, &Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let backup = stage.with_added_extension("previous");
    fs::create_dir(&backup)?;
    let mut moves = Vec::new();
    let mut move_path = |from: &Path, to: &Path| -> std::io::Result<()> {
        install(from, to)?;
        moves.push((from.to_owned(), to.to_owned()));
        Ok(())
    };
    let result = (|| {
        // Retire obsolete compressed pages here too, before any of their dependencies.
        for name in ["fonts/ui", "index.html.gz", "index.html.br"] {
            let live = out.join(name);
            let new = stage.join(name);
            if live.try_exists()? {
                let saved = backup.join(if name == "fonts/ui" { "ui" } else { name });
                move_path(&live, &saved)?;
            }
            if new.try_exists()? {
                if name == "fonts/ui" {
                    fs::create_dir_all(out.join("fonts"))?;
                }
                move_path(&new, &live)?;
            }
        }
        move_path(&stage.join(INDEX), &out.join(INDEX))
    })();
    if let Err(error) = result {
        let mut failure = None;
        for (from, to) in moves.into_iter().rev() {
            if let Err(e) = install(&to, &from) {
                failure.get_or_insert_with(|| format!("{} to {}: {e}", to.display(), from.display()));
            }
        }
        if let Some(e) = failure {
            return Err(std::io::Error::other(format!("{error}; restore failed: {e}; recover previous outputs from {}", backup.display())));
        }
        fs::remove_dir(&backup)?;
        return Err(error);
    }
    // The new page is live. A leftover backup must not prevent retirement of obsolete assets.
    if let Err(error) = fs::remove_dir_all(&backup) {
        eprintln!("warning: published site but could not remove {}: {error}", backup.display());
    }
    Ok(())
}

fn fingerprint(out: &Path, file: &str) -> Result<String, String> {
    let path = out.join(file);
    let (stem, ext) = file.rsplit_once('.').ok_or_else(|| format!("{file}: missing file extension"))?;
    let name = format!("asset-{stem}.{}.{ext}", crate::file_sha256(&path)?);
    fs::rename(path, out.join(&name)).map_err(|e| format!("rename {file}: {e}"))?;
    Ok(name)
}

fn rewrite(out: &Path, file: &str, links: &[(&str, &str)]) -> Result<(), String> {
    let path = out.join(file);
    let mut text = fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?;
    for &(from, to) in links {
        if !text.contains(from) {
            return Err(format!("{file}: missing reference to {from}"));
        }
        text = text.replace(from, to);
    }
    fs::write(path, text).map_err(|e| format!("{file}: {e}"))
}

/// Return exactly the final names to compress, after wasm-opt and font selection.
pub(super) fn link(out: &Path, dev: bool, chinese_font: bool) -> Result<Vec<String>, String> {
    for file in [INDEX, WORKER] {
        fs::copy(crate::root().join("apps/lightcraft-web").join(file), out.join(file)).map_err(|e| format!("copy {file}: {e}"))?;
    }
    let mut files = vec![INDEX.to_owned()];
    if dev {
        files.extend([WASM, GLUE, WORKER].map(str::to_owned));
    } else {
        let wasm = fingerprint(out, WASM)?;
        rewrite(out, GLUE, &[(WASM, &wasm)])?;
        let glue = fingerprint(out, GLUE)?;
        rewrite(out, WORKER, &[(GLUE, &glue)])?;
        let worker = fingerprint(out, WORKER)?;
        rewrite(out, INDEX, &[(WASM, &wasm), (GLUE, &glue), (WORKER, &worker)])?;
        files.extend([wasm, glue, worker]);
    }
    if !chinese_font {
        rewrite(out, INDEX, &[("./lightcraft_zh_hans.otf", "")])?;
    } else if dev {
        files.push(CHINESE_FONT_FILE.to_owned());
    } else {
        let font = fingerprint(out, CHINESE_FONT_FILE)?;
        rewrite(out, INDEX, &[(CHINESE_FONT_FILE, &font)])?;
        files.push(font);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(out: &Path, module: &[u8], dev: bool, font: bool) {
        rebuild(out, |dir| {
            fs::write(dir.join(WASM), module).unwrap();
            fs::write(dir.join(GLUE), "new URL('lightcraft_web_bg.wasm', import.meta.url)").unwrap();
            if font {
                fs::write(dir.join(CHINESE_FONT_FILE), b"font").unwrap();
                fs::write(dir.join(CHINESE_FONT_LICENSE_FILE), b"licence").unwrap();
            }
            super::super::finish_bundle(dir, dev, font)
        })
        .unwrap();
    }

    fn asset(out: &Path, source: &str) -> String {
        let (stem, ext) = source.rsplit_once('.').unwrap();
        let names: Vec<_> = fs::read_dir(out)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| generated(name) && name.starts_with(&format!("asset-{stem}.")) && name.ends_with(&format!(".{ext}")))
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let name = &names[0];
        let digest = crate::file_sha256(&out.join(name)).unwrap();
        assert_eq!(name, &format!("asset-{stem}.{digest}.{ext}"));
        for ext in ["gz", "br"] {
            assert!(out.join(format!("{name}.{ext}")).is_file());
        }
        assert!(!out.join(source).exists());
        name.clone()
    }

    #[test]
    fn compressed_pages_also_follow_every_asset() {
        let mut files = ["index.html.br", "worker.js", INDEX, "index.html.gz", "worker.js.br", WASM, "worker.js.gz"].map(str::to_owned);
        dependencies_first(&mut files);
        for page in [INDEX, "index.html.br", "index.html.gz"] {
            let position = files.iter().position(|name| name == page).unwrap();
            for dependency in [WORKER, "worker.js.br", "worker.js.gz", WASM] {
                assert!(files.iter().position(|name| name == dependency).unwrap() < position, "{dependency} before {page}");
            }
        }
    }

    #[test]
    fn overlapping_builds_publish_one_generation_at_a_time() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-overlap-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        let first = base.join("first");
        fs::create_dir(&first).unwrap();
        fs::write(first.join(WORKER), b"first").unwrap();
        let old = fingerprint(&first, WORKER).unwrap();
        fs::write(first.join(INDEX), &old).unwrap();
        let stage = rebuild(&out, |second| {
            fs::write(second.join(WORKER), b"second").unwrap();
            let new = fingerprint(second, WORKER)?;
            fs::write(second.join(INDEX), &new).unwrap();
            // Both builds are ready. Probe contention from a separate handle during real
            // publication rather than guessing when two threads will reach the same rename.
            publish(&first, &out, |src, dst| {
                let waiter = publication_file(&out)?;
                assert!(matches!(waiter.try_lock(), Err(fs::TryLockError::WouldBlock)));
                fs::rename(src, dst)
            })
            .unwrap();
            assert_eq!(fs::read(out.join(&old)).unwrap(), b"first");
            assert!(second.join(&new).is_file());
            Ok(second.to_owned())
        })
        .unwrap();
        assert!(!stage.exists());
        let worker = fs::read_to_string(out.join(INDEX)).unwrap();
        assert_eq!(fs::read(out.join(worker)).unwrap(), b"second");
        assert!(!out.join(old).exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_install_restores_the_previous_ui_fonts_and_pages() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-install-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        let stage = base.join("next");
        let backup = stage.with_added_extension("previous");
        let pages = [INDEX, "index.html.gz", "index.html.br"];
        for (dir, face, bytes) in [(&out, "old.ttf", "old"), (&stage, "new.ttf", "new")] {
            fs::create_dir_all(dir.join("fonts/ui")).unwrap();
            fs::write(dir.join("fonts/ui").join(face), bytes).unwrap();
            for page in pages {
                fs::write(dir.join(page), bytes).unwrap();
            }
        }
        fs::write(out.join("fonts/custom.txt"), b"keep").unwrap();
        for fault in [WORKER, "fonts/ui", "index.html.gz", "index.html.br", INDEX] {
            fs::write(stage.join(WORKER), b"worker").unwrap();
            let error = publish(&stage, &out, |src, dst| {
                if src == stage.join(fault) {
                    return Err(std::io::Error::other("install fault"));
                }
                fs::rename(src, dst)
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "install fault", "{fault}");
            for file in pages.into_iter().chain(["fonts/ui/old.ttf"]) {
                assert_eq!(fs::read(out.join(file)).unwrap(), b"old", "{fault}: {file}");
            }
            assert!(!out.join("fonts/ui/new.ttf").exists());
            assert!(!backup.exists());
        }
        publish(&stage, &out, |src, dst| fs::rename(src, dst)).unwrap();
        for file in pages.into_iter().chain(["fonts/ui/new.ttf"]) {
            assert_eq!(fs::read(out.join(file)).unwrap(), b"new");
        }
        assert!(!out.join("fonts/ui/old.ttf").exists());
        assert_eq!(fs::read(out.join("fonts/custom.txt")).unwrap(), b"keep");
        assert!(!backup.exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn backup_cleanup_failure_after_commit_still_retires_obsolete_assets() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-cleanup-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        let stage = base.join("next");
        fs::create_dir(&out).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(out.join(INDEX), b"old page").unwrap();
        fs::write(out.join("worker.js.br"), b"obsolete").unwrap();
        fs::write(stage.join(INDEX), b"new page").unwrap();
        publish(&stage, &out, |src, dst| {
            fs::rename(src, dst)?;
            // Make the empty backup disappear just before cleanup, without relying on permissions.
            if src == stage.join(INDEX) {
                fs::remove_dir(stage.with_added_extension("previous"))?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(out.join(INDEX)).unwrap(), b"new page");
        assert!(!out.join("worker.js.br").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_restore_keeps_the_previous_fonts_outside_stage_cleanup() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-restore-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        let stage = base.join("next");
        let backup = stage.with_added_extension("previous");
        fs::create_dir_all(out.join("fonts/ui")).unwrap();
        fs::write(out.join("fonts/ui/old.ttf"), b"old").unwrap();
        fs::write(out.join(INDEX), b"old page").unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join(INDEX), b"new page").unwrap();
        let error = publish(&stage, &out, |src, dst| {
            if src == stage.join(INDEX) || src == backup.join("ui") {
                return Err(std::io::Error::other("rename fault"));
            }
            fs::rename(src, dst)
        })
        .unwrap_err();
        fs::remove_dir_all(stage).unwrap();
        assert!(error.to_string().contains(&backup.display().to_string()));
        assert_eq!(fs::read(backup.join("ui/old.ttf")).unwrap(), b"old");
        assert_eq!(fs::read(out.join(INDEX)).unwrap(), b"old page");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_link_keeps_the_previous_page_assets_and_fonts() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-rebuild-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        fs::create_dir_all(out.join("fonts/ui")).unwrap();
        let old = [INDEX, "index.html.br", WORKER, "fonts/ui/face.ttf", "fonts/custom.txt"];
        for file in old {
            fs::write(out.join(file), b"previous").unwrap();
        }
        let result = rebuild(&out, |dir| {
            fs::write(dir.join(WASM), b"next").unwrap();
            fs::write(dir.join(GLUE), b"missing the wasm reference").unwrap();
            super::super::finish_bundle(dir, false, false)
        });
        assert!(result.unwrap_err().contains("missing reference"));
        for file in old {
            assert_eq!(fs::read(out.join(file)).unwrap(), b"previous");
        }
        stage(&out, b"next", true, false);
        assert!(!out.join("fonts/ui").exists());
        assert_eq!(fs::read(out.join("fonts/custom.txt")).unwrap(), b"previous");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn release_links_follow_the_final_bytes_across_rebuilds() {
        let base = std::env::temp_dir().join(format!("lightcraft-web-hashes-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let out = base.join("site");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("asset-worker.local.js"), b"keep").unwrap();
        fs::write(out.join("worker.js.br"), b"old").unwrap();
        stage(&out, b"one", false, true);
        assert!(!out.join("worker.js.br").exists());
        let page = fs::read_to_string(out.join(INDEX)).unwrap();
        let [wasm, glue, worker, font] = ASSETS.map(|file| asset(&out, file));
        for url in [&wasm, &glue, &worker, &font] {
            assert!(page.contains(&format!("./{url}")));
        }
        assert!(fs::read_to_string(out.join(&worker)).unwrap().contains(&format!("./{glue}")));
        assert!(fs::read_to_string(out.join(&glue)).unwrap().contains(&wasm));
        assert!(out.join(CHINESE_FONT_LICENSE_FILE).is_file());
        stage(&out, b"two", false, true);
        for (file, old) in [(WASM, wasm), (GLUE, glue), (WORKER, worker)] {
            assert_ne!(asset(&out, file), old);
            assert!(!out.join(format!("{old}.gz")).exists() && !out.join(format!("{old}.br")).exists());
        }
        assert_eq!(asset(&out, CHINESE_FONT_FILE), font, "the font bytes did not change");
        let code = || [WASM, GLUE, WORKER].map(|file| asset(&out, file));
        let unchanged = code();
        stage(&out, b"two", false, false);
        assert_eq!(code(), unchanged, "removing the font only changes the page");
        assert!(!fs::read_to_string(out.join(INDEX)).unwrap().contains(".otf"));
        assert!(!out.join(CHINESE_FONT_LICENSE_FILE).exists());
        for suffix in ["", ".gz", ".br"] {
            assert!(!out.join(format!("{font}{suffix}")).exists());
        }
        stage(&out, b"debug", true, false);
        for name in [INDEX, WASM, GLUE, WORKER] {
            assert!(out.join(name).is_file());
            assert!(!out.join(format!("{name}.gz")).exists() && !out.join(format!("{name}.br")).exists());
        }
        assert_eq!(fs::read(out.join("asset-worker.local.js")).unwrap(), b"keep");
        fs::remove_dir_all(base).unwrap();
    }
}
