//! Issue #6069: the macOS bundle claims every photo format the importer reads, so Finder's Open
//! With offers LightCraft for it, and claims nothing the importer can't read (issue #1951).

use std::collections::BTreeSet;

/// The system's type for each extension the importer reads, as Launch Services reports it on
/// macOS (checked with `UTType(filenameExtension:)` on macOS 27). `None`: the system declares no
/// type, so the bundle claims the extension itself.
const SYSTEM_TYPES: &[(&str, Option<&str>)] = &[
    ("jpg", Some("public.jpeg")),
    ("jpeg", Some("public.jpeg")),
    ("png", Some("public.png")),
    ("tif", Some("public.tiff")),
    ("tiff", Some("public.tiff")),
    ("webp", Some("org.webmproject.webp")),
    ("heic", Some("public.heic")),
    ("heif", Some("public.heif")),
    ("avif", Some("public.avif")),
    ("jxl", Some("public.jpeg-xl")),
    ("gif", Some("com.compuserve.gif")),
    ("bmp", Some("com.microsoft.bmp")),
    ("psd", Some("com.adobe.photoshop-image")),
    ("psb", Some("com.adobe.photoshop-large-image")),
    ("dng", Some("com.adobe.raw-image")),
    ("cr2", Some("com.canon.cr2-raw-image")),
    ("cr3", Some("com.canon.cr3-raw-image")),
    ("crw", Some("com.canon.crw-raw-image")),
    ("nef", Some("com.nikon.raw-image")),
    ("nrw", Some("com.nikon.nrw-raw-image")),
    ("arw", Some("com.sony.arw-raw-image")),
    ("sr2", Some("com.sony.sr2-raw-image")),
    ("srf", Some("com.sony.raw-image")),
    ("raf", Some("com.fuji.raw-image")),
    ("orf", Some("com.olympus.raw-image")),
    ("rw2", Some("com.panasonic.rw2-raw-image")),
    ("raw", Some("com.panasonic.raw-image")),
    ("rwl", Some("com.leica.rwl-raw-image")),
    ("pef", Some("com.pentax.raw-image")),
    ("srw", Some("com.samsung.raw-image")),
    ("iiq", Some("com.phaseone.raw-image")),
    ("mrw", Some("com.konicaminolta.raw-image")),
    ("mos", Some("com.leafamerica.raw-image")),
    ("erf", Some("com.epson.raw-image")),
    ("3fr", Some("com.hasselblad.3fr-raw-image")),
    ("fff", Some("com.hasselblad.fff-raw-image")),
    ("x3f", None),
    ("kdc", None),
    ("mef", None),
];

/// What `CFBundleDocumentTypes` claims: (content types, extensions), each from an entry that
/// leaves the default app alone (rank Alternate, role Viewer).
fn claims() -> (BTreeSet<String>, BTreeSet<String>) {
    let plist = craft_plist::parse_xml(include_bytes!("../../../../packaging/macos/Info.plist.in")).expect("Info.plist.in is a property list");
    let entries = plist.get("CFBundleDocumentTypes").and_then(|v| v.as_array()).expect("the bundle declares document types");
    let strings = |entry: &craft_plist::Value, key: &str| -> Vec<String> {
        entry.get(key).and_then(|v| v.as_array()).unwrap_or_default().iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
    };
    let (mut types, mut extensions) = (BTreeSet::new(), BTreeSet::new());
    for entry in entries {
        let name = entry.get("CFBundleTypeName").and_then(|v| v.as_str()).unwrap_or("?");
        assert_eq!(entry.get("LSHandlerRank").and_then(|v| v.as_str()), Some("Alternate"), "{name}: LightCraft must never become the default app");
        assert_eq!(entry.get("CFBundleTypeRole").and_then(|v| v.as_str()), Some("Viewer"), "{name}: LightCraft doesn't change the file");
        let (t, e) = (strings(entry, "LSItemContentTypes"), strings(entry, "CFBundleTypeExtensions"));
        // Launch Services ignores an entry's extensions when it lists content types
        assert!(t.is_empty() != e.is_empty(), "{name}: content types or extensions, not both or neither");
        types.extend(t);
        extensions.extend(e);
    }
    (types, extensions)
}

#[test]
fn finder_offers_lightcraft_for_exactly_the_formats_it_imports() {
    let (types, extensions) = claims();
    let mut wanted_types = BTreeSet::new();
    let mut wanted_extensions = BTreeSet::new();
    for ext in lightcraft_engine::import::EXTENSIONS {
        let Some((_, system)) = SYSTEM_TYPES.iter().find(|(e, _)| e == ext) else {
            panic!("the importer reads .{ext}: add its system type to SYSTEM_TYPES and Info.plist.in");
        };
        match system {
            Some(uti) => wanted_types.insert(uti.to_string()),
            None => wanted_extensions.insert(ext.to_string()),
        };
    }
    assert_eq!(types, wanted_types, "Info.plist.in's content types and the importer's formats differ");
    assert_eq!(extensions, wanted_extensions, "Info.plist.in's claimed extensions and the importer's formats differ");
}
