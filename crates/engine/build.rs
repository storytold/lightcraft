//! Optional build input: with `CRAFT_FONTS_DIR=<storytold/craft-fonts checkout>`, embed every font
//! in its `fonts/manifest.txt` as `CRAFT_FONTS` (see src/fonts.rs). Unset, `CRAFT_FONTS` is empty.
//! Recipe from craft-fonts' docs/integration.md; craft-fonts is never a Cargo dependency, and this
//! script only reads a local directory (no network).
//!
//! wasm32 embeds BIZ UDPGothic Regular (~4.5 MB), Noto Sans Thai (~214 KiB), Noto Sans Georgian
//! and Noto Sans Hebrew Regular (~65 KiB, for Hebrew file and folder names), to keep the `.wasm`
//! within the web size budget (Cloudflare serves at most 25 MiB per file); the export watermark
//! falls back to it there. Native builds embed every font.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

mod served_fonts;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/crs/registry.json");
    println!("cargo::rerun-if-env-changed=CRAFT_FONTS_DIR");
    println!("cargo::rerun-if-env-changed=CRAFT_FONTS_REQUIRED");
    if let Err(e) = generate_registry() {
        // cargo::error fails the build once this script exits: a stale OUT_DIR never compiles
        println!("cargo::error={e}");
    }
    let required = std::env::var_os("CRAFT_FONTS_REQUIRED").is_some();
    let mut src = String::from("pub static CRAFT_FONTS: &[CraftFont] = &[\n");
    let mut embedded = 0;
    if let Some(dir) = std::env::var_os("CRAFT_FONTS_DIR").map(PathBuf::from).map(resolve) {
        match craft_fonts(&dir, required) {
            Ok(entries) => {
                embedded = entries.lines().count();
                src.push_str(&entries);
            }
            Err(e) if required => {
                println!("cargo::error=CRAFT_FONTS_DIR={}: {e}", dir.display());
            }
            Err(e) => println!("cargo::warning=building without craft-fonts: CRAFT_FONTS_DIR={}: {e}", dir.display()),
        }
    } else if required {
        println!("cargo::error=CRAFT_FONTS_REQUIRED is set but CRAFT_FONTS_DIR is missing");
    }
    src.push_str("];\n");
    // Without them the app still runs and every language still selectable, so Chinese and Japanese
    // just paint boxes — the one failure a user cannot diagnose from what they see.
    if embedded == 0 {
        println!(
            "cargo::warning=no craft-fonts embedded: Chinese and Japanese text will render as empty boxes. \
             Clone https://github.com/storytold/craft-fonts next to this repo and rebuild with \
             CRAFT_FONTS_DIR=../craft-fonts"
        );
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let out = out_dir.join("craft_fonts.rs");
    if let Err(e) = std::fs::write(&out, src) {
        println!("cargo::error=writing {}: {e}", out.display());
    }
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "wasm32");
    if wasm {
        let dir = std::env::var_os("CRAFT_FONTS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).map(resolve);
        if let Err(e) = served_fonts::generate(dir, &out_dir, required) {
            println!("cargo::error=served craft-fonts: {e}");
        }
    }
}

/// Resolve a relative `CRAFT_FONTS_DIR` against both roots a caller might mean: a build script's
/// cwd is the *package* root (`crates/engine`), while the `../craft-fonts` the README and
/// craft-fonts' docs use is written relative to the *workspace* root and would otherwise resolve
/// to `crates/craft-fonts`.
fn resolve(dir: PathBuf) -> PathBuf {
    if dir.is_absolute() {
        return dir;
    }
    let package = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let workspace = package.parent().and_then(Path::parent).unwrap_or(package.as_path());
    let candidates = [workspace.join(&dir), package.join(&dir)];
    candidates.iter().find(|candidate| candidate.is_dir()).cloned().unwrap_or_else(|| candidates[0].clone())
}

/// One `CraftFont { .. }` initialiser per manifest line.
fn craft_fonts(dir: &Path, required: bool) -> Result<String, String> {
    let manifest = dir.join("fonts/manifest.txt");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let text = std::fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let root = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "wasm32");
    let mut out = String::new();
    let mut has_japanese_ui = false;
    let mut has_chinese_ui = false;
    let mut has_thai_ui = false;
    let mut has_hebrew_ui = false;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split(" | ").map(str::trim).collect();
        let [family, style, file, scripts, ..] = f.as_slice() else {
            return Err(format!("malformed manifest line: {line}"));
        };
        has_japanese_ui |= (*family, *style) == ("BIZ UDPGothic", "Regular");
        has_chinese_ui |= (*family, *style) == ("Noto Sans CJK SC", "Regular") && scripts.split(',').any(|script| script.trim() == "Hans");
        has_thai_ui |= (*family, *style) == ("Noto Sans Thai", "Regular") && scripts.split(',').any(|script| script.trim() == "Thai");
        has_hebrew_ui |= (*family, *style) == ("Noto Sans Hebrew", "Regular") && scripts.split(',').any(|script| script.trim() == "Hebr");
        if wasm && !matches!((*family, *style), ("BIZ UDPGothic" | "Noto Sans Thai" | "Noto Sans Georgian" | "Noto Sans Hebrew", "Regular")) {
            continue;
        }
        let path = dir.join(file).canonicalize().map_err(|e| format!("{file}: {e}"))?;
        // a font is a file of the checkout: a manifest entry or a link reaching outside it would
        // embed some other file of the build machine
        if !path.starts_with(&root) || !path.is_file() {
            return Err(format!("{file}: not a file inside {}", root.display()));
        }
        let shown = path.display().to_string();
        // one cargo instruction per line: a line break in the path would print a second one
        if shown.contains(['\n', '\r']) {
            return Err(format!("{file}: the path contains a line break"));
        }
        println!("cargo::rerun-if-changed={shown}");
        let scripts: Vec<String> = scripts.split(',').map(|s| format!("{:?}", s.trim())).collect();
        let _ = writeln!(
            out,
            "    CraftFont {{ family: {family:?}, style: {style:?}, scripts: &[{}], bytes: include_bytes!({:?}) }},",
            scripts.join(", "),
            path.display().to_string(),
        );
    }
    if required && !has_thai_ui {
        return Err("required Thai UI face Noto Sans Thai Regular (Thai) is missing from fonts/manifest.txt".into());
    }
    if required && !has_hebrew_ui {
        return Err("required Hebrew UI face Noto Sans Hebrew Regular (Hebr) is missing from fonts/manifest.txt".into());
    }
    if required && !has_japanese_ui {
        return Err("required Japanese UI face BIZ UDPGothic Regular is missing from fonts/manifest.txt".into());
    }
    if required && !wasm && !has_chinese_ui {
        return Err("required Simplified Chinese UI face Noto Sans CJK SC Regular (Hans) is missing from fonts/manifest.txt".into());
    }
    Ok(out)
}
const ADOBE_DOC: &str = "/// Every top-level property of Adobe's `crs:` namespace: the public exiftool XMP-crs\n/// table (revised 2026-10-28) reconciled with exiftool's own `XMP.pm` table, plus the fields\n/// Lightroom packets carry that table still lacks and the fields `docs/xmp-interop.md` names.\n/// Struct sub-fields and their flat compound names are not separate properties and are not\n/// listed (generated from registry.json).";
const MAPPED_DOC: &str = "/// Fields the mapping reads: the `docs/xmp-interop.md` table, the local-correction\n/// containers, and the process-version 2010 names (claimed on every packet, applied only\n/// when the packet carries no 2012 field names) (generated from registry.json).";
const METADATA_DOC: &str = "/// Non-rendering metadata: skipped instead of reported - the auto-tone digests (#4338)\n/// and the analysis and seed fields (#4434) (generated from registry.json).";
const REPORTED_DOC: &str =
    "/// Fields reported with a documented reason: the import says so instead of applying them\n/// (#4435, generated from registry.json).";
const NA_DOC: &str = "/// `crs:` fields that describe the packet rather than an adjustment (generated from\n/// registry.json).";
const QUIET_DOC: &str = "/// Names the report leaves out whatever their value: panel switches and names that change\n/// nothing by themselves (generated from registry.json); the value-conditional fields are\n/// reported away from their default and live in the reported list instead.";

/// Parse `src/crs/registry.json` and write the `crs::registry` constants to `OUT_DIR`. A bad row
/// fails the build naming the field and the reason.
fn generate_registry() -> Result<(), String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/crs/registry.json");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("registry.json: {e}"))?;
    let rows = doc.get("fields").and_then(|f| f.as_array()).ok_or("registry.json: fields is not an array")?;
    let mut adobe: Vec<(&str, Option<&str>)> = Vec::new();
    let mut mapped: Vec<(&str, Option<&str>)> = Vec::new();
    let mut metadata: Vec<(&str, Option<&str>)> = Vec::new();
    let mut reported: Vec<(&str, Option<&str>)> = Vec::new();
    let mut bookkeeping: Vec<(&str, Option<&str>)> = Vec::new();
    let mut quiet: Vec<(&str, Option<&str>)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (i, row) in rows.iter().enumerate() {
        let at = |e: &str| format!("registry.json row {}: {e}", i + 1);
        let name = row.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).ok_or_else(|| at("missing name"))?;
        if !seen.insert(name) {
            return Err(at("duplicate name"));
        }
        // the reference for "an Adobe field" is the shape every crs: property has: an ASCII
        // identifier starting with a capital (a second catalog would just duplicate this file)
        if !name.starts_with(|c: char| c.is_ascii_uppercase()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(at(&format!("{name:?} is not an Adobe crs field name (an ASCII identifier starting with a capital)")));
        }
        let note = row.get("note").and_then(|n| n.as_str());
        let decisions = match row.get("decision") {
            Some(serde_json::Value::String(d)) => vec![d.as_str()],
            Some(serde_json::Value::Array(ds)) => {
                ds.iter().map(|d| d.as_str().ok_or_else(|| at("a decision is not a string"))).collect::<Result<Vec<_>, _>>()?
            }
            _ => return Err(at("missing decision")),
        };
        if decisions.is_empty() {
            return Err(at("an empty decision list"));
        }
        let mut content = 0;
        let mut used = std::collections::BTreeSet::new();
        for d in decisions {
            if !used.insert(d) {
                return Err(at(&format!("the repeated decision {d:?}")));
            }
            match d {
                "mapped" => {
                    mapped.push((name, note));
                    content += 1;
                }
                "metadata" => {
                    metadata.push((name, note));
                    content += 1;
                }
                "reported" => {
                    reported.push((name, note));
                    content += 1;
                }
                "bookkeeping" => bookkeeping.push((name, note)),
                "quiet" => quiet.push((name, note)),
                other => return Err(at(&format!("unknown decision {other:?}"))),
            }
        }
        if content > 1 {
            return Err(at("more than one content decision"));
        }
        adobe.push((name, None));
    }
    let mut src = String::new();
    emit(&mut src, "ADOBE_CRS_FIELDS", ADOBE_DOC, "", &adobe);
    emit(&mut src, "MAPPED_CRS_FIELDS", MAPPED_DOC, "", &mapped);
    emit(&mut src, "METADATA_SKIPPED_CRS_FIELDS", METADATA_DOC, "", &metadata);
    emit(&mut src, "REPORTED_CRS_FIELDS", REPORTED_DOC, "", &reported);
    emit(&mut src, "NON_ADJUSTMENT", NA_DOC, "crs:", &bookkeeping);
    emit(&mut src, "QUIET_NAMES", QUIET_DOC, "", &quiet);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default()).join("crs_registry.rs");
    std::fs::write(&out, src).map_err(|e| format!("writing {}: {e}", out.display()))
}

/// One `pub const ... = ["name", ...]` list per classification, a field's note kept as the
/// comment above it.
fn emit(src: &mut String, const_name: &str, doc: &str, prefix: &str, rows: &[(&str, Option<&str>)]) {
    src.push_str(doc);
    src.push('\n');
    src.push_str(&format!("pub const {const_name}: &[&str] = &[\n"));
    for (name, note) in rows {
        if let Some(n) = note {
            for line in n.lines() {
                src.push_str(&format!("    // {line}\n"));
            }
        }
        // Debug-escaped: a hand-edited name with a quote or newline stays a valid literal
        let full = format!("{prefix}{name}");
        src.push_str(&format!("    {full:?},\n"));
    }
    src.push_str("];\n\n");
}
