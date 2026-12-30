//! Fonts a web host adds beside the app, without building it again (issue #7503).
//!
//! The host lists them in [`MANIFEST_URL`] next to `index.html`, in craft-fonts' manifest format. This is the part that
//! needs no browser: the lines become [`ServedFace`]s, which the UI's font stack fetches when text needs their script.
//! `docs/web.md` describes the file for hosts.

use craft_fonts_build::{ManifestEntry, ServedFace, UI_ROLE, coverage, parse_manifest};

/// Where a host lists its fonts, relative to the page.
pub const MANIFEST_URL: &str = "fonts/manifest.txt";

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// How much of the file to download: enough for [`read_manifest`] to see that it is too large.
pub const MANIFEST_READ_BYTES: usize = MAX_MANIFEST_BYTES + 1;
/// Bounds every field of a line, and the number of its scripts, at once.
const MAX_LINE_BYTES: usize = 2000;
const MAX_FACES: usize = 64;
/// A file that isn't a manifest has a bad line for every line it has.
const MAX_WARNINGS: usize = 8;

const HOST_SUFFIX: &str = " (host)";

/// The scripts Inter, LightCraft's own font, draws.
const OWN_SCRIPTS: &[&str] = &["Latn", "Grek", "Cyrl"];

/// The scripts the UI's font stack asks other fonts for (craft-libs' `ui-contract`, `fonts/script.rs`). A font listed
/// only for another one would never be fetched.
pub const SCRIPTS: &[&str] = &[
    "Arab", "Armn", "Beng", "Bopo", "Deva", "Ethi", "Geor", "Gujr", "Guru", "Hang", "Hani", "Hans", "Hant", "Hant-HK", "Hebr", "Hira", "Jpan",
    "Kana", "Khmr", "Knda", "Kore", "Laoo", "Mlym", "Mong", "Mymr", "Orya", "Sinh", "Syrc", "Taml", "Telu", "Thaa", "Thai", "Tibt", "Zmth", "Zsye",
    "Zsym",
];

/// The [`SCRIPTS`] that LightCraft's own Simplified Chinese font draws. The web app loads it at every start, and a font
/// is asked for only when text has a character that no loaded one draws.
const CHINESE_FONT_SCRIPTS: &[&str] = &["Bopo", "Hang", "Hani", "Hans", "Hant", "Hant-HK", "Hira", "Jpan", "Kana", "Kore"];

/// What a host's font list says.
#[derive(Debug, Default)]
pub struct HostManifest {
    /// The fonts to fetch on demand, in the file's order.
    pub faces: Vec<ServedFace>,
    /// What is wrong with the file, for the browser's console.
    pub warnings: Vec<String>,
}

impl HostManifest {
    fn warn(&mut self, line: usize, reason: &str) {
        match self.warnings.len().cmp(&MAX_WARNINGS) {
            std::cmp::Ordering::Less => self.warnings.push(format!("line {line}: {reason}")),
            std::cmp::Ordering::Equal => self.warnings.push("there are more lines with problems".into()),
            std::cmp::Ordering::Greater => {}
        }
    }
}

/// Read a host's font list. A line that can't be used is left out and named in the warnings; the others still count.
/// The fonts' names live as long as the program, so call it once.
pub fn read_manifest(text: &str) -> HostManifest {
    let mut read = HostManifest::default();
    // (counted as downloaded, so that no more than [`MANIFEST_READ_BYTES`] tells it)
    let too_large = text.len() > MAX_MANIFEST_BYTES;
    let text = text.trim_start_matches('\u{feff}');
    // a server that answers a missing file with its start page has no list
    if text.trim_start().starts_with('<') {
        return read;
    }
    if too_large {
        read.warnings.push(format!("the file is larger than {} KiB, so none of its fonts are used", MAX_MANIFEST_BYTES / 1024));
        return read;
    }
    for (i, text) in text.lines().enumerate() {
        let line = i + 1;
        if text.len() > MAX_LINE_BYTES {
            read.warn(line, "the line is too long");
            continue;
        }
        // one line at a time: the parser stops at the first bad one
        let entry = match parse_manifest(text) {
            Ok(entries) => entries.into_iter().next(),
            Err(e) => {
                read.warn(line, &e.reason);
                continue;
            }
        };
        let Some(entry) = entry else { continue };
        if read.faces.len() == MAX_FACES {
            read.warn(line, &format!("only the first {MAX_FACES} fonts are used"));
            break;
        }
        let (scripts, unknown) = scripts_of(&entry);
        if !unknown.is_empty() {
            read.warn(line, &format!("LightCraft doesn't load fonts for {} (the hosting notes list the script codes)", unknown.join(", ")));
        }
        match served_face(&entry, scripts) {
            Ok(face) if read.faces.iter().any(|known| known.name() == face.name()) => read.warn(line, "this family and style are already listed"),
            Ok(face) => {
                if face.integrity.is_empty() {
                    read.warn(line, "no valid sha256, so the font is loaded without checking it");
                }
                read.faces.push(face);
            }
            Err(reason) => read.warn(line, reason),
        }
    }
    read.faces = with_bold(&read.faces);
    read
}

/// The families of `faces` listed only for scripts that LightCraft's own Simplified Chinese font draws: with that font
/// loaded, they are not downloaded until text has a character it lacks.
pub fn behind_chinese_font(faces: &[ServedFace]) -> Vec<&'static str> {
    let mut families = Vec::new();
    for face in faces.iter().filter(|face| face.scripts.iter().all(|script| CHINESE_FONT_SCRIPTS.contains(script))) {
        let family = face.family.trim_end_matches(HOST_SUFFIX);
        if !families.contains(&family) {
            families.push(family);
        }
    }
    families
}

/// The scripts of `entry` that its font is fetched for, and the ones no text would ever ask it for.
fn scripts_of(entry: &ManifestEntry) -> (Vec<&'static str>, Vec<&str>) {
    let (mut scripts, mut unknown) = (Vec::new(), Vec::new());
    for tag in &entry.scripts {
        let code = script_code(tag);
        match SCRIPTS.iter().find(|script| **script == code) {
            Some(script) if !scripts.contains(script) => scripts.push(*script),
            None if !OWN_SCRIPTS.contains(&code) => unknown.push(tag.as_str()),
            _ => {}
        }
    }
    (scripts, unknown)
}

fn served_face(entry: &ManifestEntry, scripts: Vec<&'static str>) -> Result<ServedFace, &'static str> {
    if entry.role.as_deref().is_some_and(|role| role != UI_ROLE) {
        return Err("a font with this role isn't used for other scripts");
    }
    // the styles the font stack chooses from
    let styles = ["Regular", "SemiBold", "Bold"];
    let style = styles.into_iter().find(|s| entry.style.eq_ignore_ascii_case(s)).ok_or("the style must be Regular, SemiBold or Bold")?;
    if !inside_site(&entry.file) {
        return Err("the file must be a relative path inside the site");
    }
    if scripts.is_empty() {
        return Err("no script to use the font for (Latn, Grek and Cyrl are drawn in LightCraft's own font)");
    }
    Ok(ServedFace {
        // never the name of one of the app's own faces, which stay behind it for what the file lacks
        family: leak(&format!("{}{HOST_SUFFIX}", entry.family)),
        style,
        scripts: scripts.leak(),
        index: entry.index,
        // A file is fetched, and judged, by its URL. Each font of a collection gets one of its own, so that an index the
        // collection doesn't have leaves the others.
        url: leak(&if entry.index == 0 { entry.file.clone() } else { format!("{}#{}", entry.file, entry.index) }),
        size: 0,
        integrity: leak(&integrity(&entry.sha256)),
        // Which characters the file has is known once it is here ([`read_coverage`]). Until then it stands for every
        // character of its scripts: the font stack asks a face only for those.
        coverage: coverage::encode(&[(0, u32::from(char::MAX))]).leak(),
    })
}

/// Strong text takes a bold face before a regular one, so it would pass over a family listed only as Regular for a bold
/// face of the app's own. The one file then stands for both (a variable font draws heavier from it).
fn with_bold(faces: &[ServedFace]) -> Vec<ServedFace> {
    let mut all = Vec::with_capacity(faces.len());
    for face in faces {
        all.push(*face);
        if face.style == "Regular" && !faces.iter().any(|other| other.family == face.family && other.style != face.style) {
            all.push(ServedFace { style: "Bold", ..*face });
        }
    }
    all
}

/// The characters face `index` of the font file `bytes` maps, as [`ServedFace::coverage`] holds them. `None` for
/// anything the UI can't draw with: egui panics on such a file, so it must never get there.
pub fn read_coverage(bytes: &[u8], index: u32) -> Option<Vec<u8>> {
    ab_glyph::FontRef::try_from_slice_and_index(bytes, index).ok()?;
    coverage::of_face(bytes, index)
}

/// Whether `path` names a file below the page: no scheme, root, `..`, query or fragment. `%` is refused whole, as it
/// can spell any of them.
fn inside_site(path: &str) -> bool {
    !path.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | ':' | '?' | '#' | '%'))
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// The script of `tag` as the font stack knows it: an ISO 15924 code. A region (`Arab-IR`) is dropped, but for the one
/// that has letter shapes of its own there (`Hant-HK`).
fn script_code(tag: &str) -> &str {
    if tag == "Hant-HK" { tag } else { tag.split('-').next().unwrap_or_default() }
}

/// The Subresource Integrity value of a hex SHA-256; empty (no check) for anything else.
fn integrity(sha256: &str) -> String {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return String::new();
    }
    let digest: Vec<u8> = (0..32).filter_map(|i| u8::from_str_radix(sha256.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    format!("sha256-{}", craft_mime::transfer::base64(&digest))
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-256 of no bytes, and its Subresource Integrity value.
    const SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const SRI: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

    fn line(family: &str, file: &str, scripts: &str, sha256: &str) -> String {
        format!("{family} | Regular | {file} | {scripts} | OFL-1.1 | fonts/OFL.txt | {sha256} | https://example.com\n")
    }

    #[test]
    fn a_bad_line_leaves_the_fonts_around_it() {
        let text = format!(
            "\u{feff}# our fonts\n\n{}Vazirmatn | Regular\n{}",
            line("Vazirmatn", "fonts/v.ttf", "Arab,Latn", SHA),
            line("Noto Sans Lao", "fonts/lao.ttf", "Laoo", "not a hash"),
        );
        let read = read_manifest(&text);
        let regular: Vec<_> = read.faces.iter().filter(|f| f.style == "Regular").map(|f| (f.url, f.scripts, f.integrity)).collect();
        assert_eq!(regular, [("fonts/v.ttf", ["Arab"].as_slice(), SRI), ("fonts/lao.ttf", ["Laoo"].as_slice(), "")]);
        // the cut line, and the hash that checks nothing
        assert_eq!(read.warnings.len(), 2, "{:?}", read.warnings);
        assert!(read.warnings[0].starts_with("line 4:") && read.warnings[1].starts_with("line 5:"), "{:?}", read.warnings);
    }

    /// The font stack looks scripts up by their plain codes.
    #[test]
    fn a_region_after_the_script_does_not_hide_the_font() {
        let scripts = |tags: &str| read_manifest(&line("A", "fonts/a.ttf", tags, SHA)).faces.first().map(|f| f.scripts.to_vec());
        assert_eq!(scripts("Arab-IR,Arab"), Some(vec!["Arab"]));
        assert_eq!(scripts("Hant-TW,Hant-HK"), Some(vec!["Hant", "Hant-HK"]));
        assert_eq!(scripts("Latn-US"), None, "Inter's own");
    }

    /// A font for a script no text asks for would never be fetched, and nothing would say why.
    #[test]
    fn a_script_the_app_loads_no_font_for_is_named() {
        let read = read_manifest(&line("Noto Sans Cherokee", "fonts/cher.ttf", "Cher", SHA));
        assert!(read.faces.is_empty() && read.warnings.iter().any(|w| w.contains("Cher")), "{read:?}");
        let read = read_manifest(&line("Noto Sans", "fonts/a.ttf", "Latn,Cher,Arab", SHA));
        assert_eq!(read.faces[0].scripts, ["Arab"]);
        assert!(read.warnings.len() == 1 && read.warnings[0].contains("Cher") && !read.warnings[0].contains("Latn"), "{:?}", read.warnings);
    }

    #[test]
    fn a_file_outside_the_site_is_refused() {
        for path in [
            "/fonts/a.ttf",
            "//example.com/a.ttf",
            "https://example.com/a.ttf",
            "data:font/ttf,a",
            "../a.ttf",
            "fonts/../../a.ttf",
            "fonts/./a.ttf",
            "fonts//a.ttf",
            "fonts\\a.ttf",
            "fonts/%2e%2e/a.ttf",
            "fonts%2fa.ttf",
            "fonts/a.ttf?v=1",
            "fonts/a\t.ttf",
            "fonts/a.ttf#x#0",
        ] {
            let read = read_manifest(&line("A", path, "Arab", SHA));
            assert!(read.faces.is_empty() && read.warnings.len() == 1, "{path}: {read:?}");
        }
        for path in ["fonts/Vazirmatn[wght].ttf", "fonts/وزیر.ttf"] {
            assert_eq!(read_manifest(&line("A", path, "Arab", SHA)).faces[0].url, path);
        }
    }

    #[test]
    fn size_and_number_of_fonts_are_limited() {
        let families = |text: &str| read_manifest(text).faces.iter().filter(|f| f.style == "Regular").count();
        let many: String = (0..2 * MAX_FACES).map(|i| line(&format!("Font {i}"), "fonts/a.ttf", "Arab", SHA)).collect();
        assert_eq!(families(&many), MAX_FACES);
        let one = line("A", "fonts/a.ttf", "Arab", SHA);
        let long = line(&"a".repeat(MAX_LINE_BYTES), "fonts/a.ttf", "Arab", SHA);
        assert_eq!(families(&format!("{long}{one}")), 1, "only the short line");
        for start in ["", "\u{feff}"] {
            let large = format!("{start}{one}{}", "# a comment\n".repeat(MAX_MANIFEST_BYTES / 10));
            assert_eq!(families(&large[..MANIFEST_READ_BYTES]), 0, "what is downloaded of it");
        }
    }

    /// Many servers answer a missing file with a page and "200 OK".
    #[test]
    fn a_page_in_place_of_the_list_adds_nothing_and_little_to_the_log() {
        let page = read_manifest(&format!("\n<!DOCTYPE html>\n{}", "<p>a | b</p>\n".repeat(500)));
        assert!(page.faces.is_empty() && page.warnings.is_empty(), "{page:?}");
        let text = read_manifest(&"not a list\n".repeat(500));
        assert!(text.faces.is_empty() && !text.warnings.is_empty() && text.warnings.len() < 20, "{:?}", text.warnings);
    }

    #[test]
    fn only_a_font_the_ui_can_draw_with_has_coverage() {
        let inter = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let read = read_coverage(inter, 0).unwrap();
        assert!(coverage::contains(&read, 'a') && !coverage::contains(&read, 'س'));
        assert!(read_coverage(inter, 1).is_none(), "not a collection");
        assert!(read_coverage(b"<!DOCTYPE html>", 0).is_none());
        // the same tables under a signature egui doesn't take
        let mut other = inter.to_vec();
        other[..4].copy_from_slice(b"wOFF");
        assert!(read_coverage(&other, 0).is_none());
    }
}
