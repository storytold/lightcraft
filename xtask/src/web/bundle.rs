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

// package.sh includes the entire site. Retire only our own outputs, including pre-hash
// bundles and the precompressed variants of a previous release when switching to --dev.
fn generated(name: &str) -> bool {
    if name == CHINESE_FONT_LICENSE_FILE {
        return true;
    }
    let name = name.strip_suffix(".gz").or_else(|| name.strip_suffix(".br")).unwrap_or(name);
    if name == INDEX || ASSETS.contains(&name) {
        return true;
    }
    let Some(asset) = name.strip_prefix("asset-") else { return false };
    let Some((stem, rest)) = asset.split_once('.') else { return false };
    let Some((hash, ext)) = rest.split_once('.') else { return false };
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && ASSETS.contains(&format!("{stem}.{ext}").as_str())
}

pub(super) fn clean(out: &Path) -> Result<(), String> {
    for item in fs::read_dir(out).map_err(|e| format!("{}: {e}", out.display()))? {
        let entry = item.map_err(|e| e.to_string())?;
        if entry.file_name().to_str().is_some_and(generated) {
            let path = entry.path();
            fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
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
        clean(out).unwrap();
        fs::write(out.join(WASM), module).unwrap();
        fs::write(out.join(GLUE), "new URL('lightcraft_web_bg.wasm', import.meta.url)").unwrap();
        if font {
            fs::write(out.join(CHINESE_FONT_FILE), b"font").unwrap();
            fs::write(out.join(CHINESE_FONT_LICENSE_FILE), b"licence").unwrap();
        }
        super::super::finish_bundle(out, dev, font).unwrap();
    }

    fn asset(out: &Path, source: &str) -> String {
        let (stem, ext) = source.rsplit_once('.').unwrap();
        let names: Vec<_> = fs::read_dir(out)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(&format!("asset-{stem}.")) && name.ends_with(&format!(".{ext}")))
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let name = &names[0];
        let digest = crate::file_sha256(&out.join(name)).unwrap();
        assert!(name.contains(&digest));
        for ext in ["gz", "br"] {
            assert!(out.join(format!("{name}.{ext}")).is_file());
        }
        assert!(!out.join(source).exists());
        name.clone()
    }

    #[test]
    fn release_links_follow_the_final_bytes_across_rebuilds() {
        let out = std::env::temp_dir().join(format!("lightcraft-web-hashes-{}", std::process::id()));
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
        fs::remove_dir_all(out).unwrap();
    }
}
