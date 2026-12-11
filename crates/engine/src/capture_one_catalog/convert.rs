//! A read Capture One catalog as the catalog import's model ([`CatalogImport`]).
//!
//! The Lightroom catalog import turns that model into library records: it reads the originals
//! that are there, keeps the ones that are not as offline records, makes virtual copies and
//! albums, recognises an earlier import of the same catalog and does all of it in one undo step.
//! A Capture One catalog goes the same way, written in that model's terms: an image's first
//! variant is the master and its further variants are virtual copies, a project or group is a
//! collection set, and IPTC fields travel as an XMP packet.
//!
//! A smart album keeps its rule where LightCraft has a rule for every condition, else it holds
//! the photos its rule selects (see [`super::smart`]). Crop, rotation, flip and lens corrections
//! travel as develop settings to merge (`developPartial`, see [`super::geometry`]). Not carried
//! yet, and said so in the import's warnings: other adjustments. The orange and pink colour tags have no label in the library: the colour is kept with the photo
//! (`Meta::label_text`) and a keyword finds it. Each photo's row keeps what was read under
//! `captureOne`, so the import's recovery archive has it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::notice::{self, Notice};
use super::{CaptureOneCatalog, CatalogPhoto, Collection, CollectionKind, ColorTag, Original, OriginalKind, geometry, smart};
use crate::lightroom_catalog::{CatalogImport, CatalogPhoto as ImportPhoto};

/// Most warnings that name a single photo or album; the rest are counted.
const MAX_NAMED: usize = 50;
/// What marks a catalog id and a photo's identity as Capture One's in the import's index.
const PREFIX: &str = "captureone:";
/// The keyword the colour keywords are inside.
pub(super) const KEYWORD_PARENT: &str = "Capture One";

/// Read the Capture One catalog at `path` for the catalog import.
pub(crate) fn read_for_import(path: &Path, cancel: &AtomicBool) -> Result<CatalogImport, String> {
    let mut data = super::read_with_cancel(path, cancel).map(|catalog| to_import_until(catalog, cancel)).map_err(|e| e.to_string())?;
    // the smart albums stop early when cancelled: what they hold then is not the catalog's
    if cancel.load(Ordering::Relaxed) {
        return Err(super::ReadError::Cancelled.to_string());
    }
    // before the import reads any original: a catalog must not name a program as a photo (#2135)
    crate::lightroom_catalog::refuse_non_media(&mut data);
    Ok(data)
}

/// The program whose catalog `data` was read from, for the import's own messages.
pub(crate) fn program(data: &CatalogImport) -> &'static str {
    if is_capture_one(data) { "Capture One" } else { "Lightroom" }
}

/// Whether `data` was read from a Capture One catalog.
pub(crate) fn is_capture_one(data: &CatalogImport) -> bool {
    data.catalog_id.as_deref().is_some_and(|id| id.starts_with(PREFIX)) || super::locate::is_database_name(&data.source)
}

#[cfg(test)]
pub(crate) fn to_import(catalog: CaptureOneCatalog) -> CatalogImport {
    to_import_until(catalog, &AtomicBool::new(false))
}

/// [`to_import`], leaving the remaining smart albums out once `cancel` is set.
fn to_import_until(catalog: CaptureOneCatalog, cancel: &AtomicBool) -> CatalogImport {
    let mut warnings = catalog.warnings;
    if catalog.trashed > 0 {
        warnings.push(Notice::new(notice::TRASHED).count("n", catalog.trashed));
    }
    // a keystone is fitted by a search: a cancel is looked at photo by photo (the import then
    // ends as cancelled)
    let developed: Vec<Option<geometry::Develop>> =
        catalog.photos.iter().map(|p| if cancel.load(Ordering::Relaxed) { None } else { geometry::develop(p) }).collect();
    // (the counts of kept colours, adjustments and geometry left out go here once the refused
    // photos are known)
    let counts_at = warnings.len();

    // an image's first variant is the master of its further ones
    let mut masters: HashMap<i64, i64> = HashMap::new();
    let mut photos = Vec::with_capacity(catalog.photos.len());
    let mut refused = 0usize;
    // whose rows a photo without UUIDs is keyed on: the catalog's id, which its backups share
    let rows_of = catalog.document_uuid.clone().unwrap_or_else(|| catalog.database.clone());
    for (at, photo) in catalog.photos.iter().enumerate() {
        let source_id = source_id(at);
        let master = if photo.variant_index == 0 {
            masters.insert(photo.image_id, source_id);
            0
        } else {
            masters.get(&photo.image_id).copied().unwrap_or(0)
        };
        if let Original::Refused(why) = &photo.original {
            refused = refused.saturating_add(1);
            if refused <= MAX_NAMED {
                let mut line = Notice::new(notice::NOT_OPENED).text_value("image", source_id.to_string()).text_value("path", photo.path.clone());
                line.values.insert("why".into(), Notice::reason(why));
                warnings.push(line);
            }
        }
        let mut row = import_photo(photo, source_id, master, &rows_of);
        if let Some(develop) = developed.get(at).and_then(Option::as_ref).filter(|d| !d.partial.is_empty()) {
            row.image.insert("developPartial".into(), Value::Object(develop.partial.clone()));
        }
        photos.push(row);
    }
    if refused > MAX_NAMED {
        warnings.push(Notice::new(notice::MORE_NOT_OPENED).count("n", refused - MAX_NAMED));
    }

    // the counts, and a smart album's, leave out the photos the import refuses (not a type
    // LightCraft reads) and their variants
    let refused = crate::lightroom_catalog::refused_sources(&photos);
    let counts = imported_counts(&catalog.photos, &developed, &refused);
    warnings.splice(counts_at..counts_at, counts);
    let selection = Selection { photos: &catalog.photos, columns: &catalog.metadata_columns, refused: &refused, cancel };
    let (collections, members) = collections(&catalog.collections, &selection, &mut warnings);
    CatalogImport {
        source: catalog.database,
        catalog_id: catalog.document_uuid.map(|id| format!("{PREFIX}{id}")),
        catalog_path: None,
        photos,
        collections,
        members,
        collection_content: Vec::new(),
        warnings: warnings.iter().map(Notice::text).collect(),
        notices: warnings,
        skipped: Vec::new(),
        keyword_list: catalog
            .keywords
            .iter()
            .map(|k| crate::lightroom_catalog::CatalogKeyword { path: k.path.clone(), include_on_export: k.exportable })
            .collect(),
    }
}

/// The notices that count the imported photos (not those in `refused`): those whose colour the
/// library has no label for, each colour named with the keyword that finds it, those with
/// Capture One adjustments beyond the geometry `developed` carries, and the geometry settings
/// left out or not imported.
fn imported_counts(photos: &[CatalogPhoto], developed: &[Option<geometry::Develop>], refused: &HashSet<i64>) -> Vec<Notice> {
    let imported =
        || photos.iter().zip(developed).enumerate().filter(|(at, _)| !refused.contains(&source_id(*at))).map(|(_, (p, d))| (p, d.as_ref()));
    let mut notices = Vec::new();
    let kept: Vec<&str> =
        [ColorTag::Orange, ColorTag::Pink].into_iter().filter(|tag| imported().any(|(p, _)| p.color_tag == *tag)).filter_map(kept_label).collect();
    let unlabelled = imported().filter(|(p, _)| kept_label(p.color_tag).is_some()).count();
    if unlabelled > 0 {
        let keyword = |name: &str| format!("{KEYWORD_PARENT}|{name}");
        notices.push(match kept.as_slice() {
            [first, second, ..] => {
                Notice::new(notice::KEPT_COLOURS).count("n", unlabelled).text_value("first", keyword(first)).text_value("second", keyword(second))
            }
            names => Notice::new(notice::KEPT_COLOUR).count("n", unlabelled).text_value("keyword", keyword(names.first().copied().unwrap_or(""))),
        });
    }
    // adjustments beyond the geometry this import carries (all of them where it wasn't read)
    let adjusted = imported().filter(|(p, _)| p.adjusted && p.geometry.as_ref().is_none_or(|g| g.other_adjustments)).count();
    if adjusted > 0 {
        notices.push(Notice::new(notice::ADJUSTED).count("n", adjusted));
    }
    // each message once, with the number of photos it is about
    let tally = |messages: &mut dyn Iterator<Item = &'static str>| {
        let mut tally: Vec<(&'static str, usize)> = Vec::new();
        for message in messages {
            match tally.iter_mut().find(|(m, _)| *m == message) {
                Some((_, n)) => *n = n.saturating_add(1),
                None => tally.push((message, 1)),
            }
        }
        tally
    };
    for (message, n) in tally(&mut imported().filter_map(|(_, d)| d).flat_map(|d| d.left_out.iter().copied())) {
        notices.push(Notice::new(notice::GEOMETRY_LEFT_OUT).count("n", n).notice("setting", Notice::new(message)));
    }
    for (message, n) in tally(&mut imported().filter_map(|(_, d)| d?.shown_as_file)) {
        notices.push(Notice::new(notice::GEOMETRY_NOT_IMPORTED).count("n", n).notice("setting", Notice::new(message)));
    }
    notices
}

/// A photo's id in the import: its place in the catalog, from 1 (0 means "no master").
fn source_id(at: usize) -> i64 {
    i64::try_from(at).unwrap_or(i64::MAX - 1).saturating_add(1)
}

fn import_photo(photo: &CatalogPhoto, source_id: i64, master: i64, rows_of: &str) -> ImportPhoto {
    let here = photo.original == Original::Local && Path::new(&photo.path).is_file();
    let mut image: BTreeMap<String, Value> = BTreeMap::new();
    let mut set = |key: &str, value: Value| {
        image.insert(key.to_string(), value);
    };
    set("id_local", json!(source_id));
    set("masterImage", json!(master));
    if master != 0 {
        set("copyName", json!(format!("Variant {}", photo.variant_index.saturating_add(1))));
    }
    set("fileFormat", json!(file_format(photo)));
    set("fileWidth", json!(photo.width));
    set("fileHeight", json!(photo.height));
    set("rating", json!(photo.rating));
    set("pick", json!(0));
    set("colorLabels", json!(label(photo.color_tag)));
    // (always there, so a tag Capture One has since changed replaces what an earlier import kept)
    set("labelText", json!(kept_label(photo.color_tag).unwrap_or("")));
    // Capture One keeps the camera's clock as the file gives it and has no command to change it,
    // so a file that is there says it better (with its zone, when it has one); the catalog's is
    // kept for a file that has none
    if let Some(captured) = &photo.captured {
        set(if here { "captureTimeFallback" } else { "captureTime" }, json!(captured));
    }
    // what the file says when it is there; the catalog's camera and exposure fill what it leaves
    // empty, so an offline original keeps them too
    set("camera", camera(photo));
    set("captureOne", kept(photo));
    ImportPhoto {
        source_id,
        uuid: identity(photo, rows_of),
        path: photo.path.clone(),
        image,
        settings: String::new(),
        xmp: iptc_packet(photo),
        keywords: keywords(photo),
        history: Vec::new(),
        snapshots: Vec::new(),
        original: photo.original.clone(),
    }
}

/// What tells an earlier import of the same variant apart from a new photo: the variant's UUID,
/// else the image's with the variant's key, else the image's and the variant's keys in the
/// catalog `rows_of` names (its id, or its database's path). Never a photo's place in the catalog,
/// which moves when an earlier image or variant is deleted.
pub(super) fn identity(photo: &CatalogPhoto, rows_of: &str) -> String {
    let variant = photo.variant_id.map(|id| format!(":{id}")).unwrap_or_default();
    match (photo.variant_uuid.is_empty(), photo.image_uuid.is_empty()) {
        (false, _) => format!("{PREFIX}{}", photo.variant_uuid),
        (true, false) => format!("{PREFIX}image:{}{variant}", photo.image_uuid),
        (true, true) => format!("{PREFIX}{rows_of}:row:{}{variant}", photo.image_id),
    }
}

/// The format of a record whose file isn't read: `RAW` makes it a raw photo and `VIDEO` a video,
/// as in a Lightroom catalog; anything else is the file's extension.
fn file_format(photo: &CatalogPhoto) -> String {
    match photo.kind {
        OriginalKind::Raw => "RAW".into(),
        OriginalKind::Movie => "VIDEO".into(),
        OriginalKind::Raster | OriginalKind::Unknown => {
            let extension = Path::new(&photo.file_name).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
            if extension.len() <= 8 && extension.chars().all(|c| c.is_ascii_alphanumeric()) { extension } else { String::new() }
        }
    }
}

/// The library's label for a colour tag. Orange and pink have none.
fn label(tag: ColorTag) -> &'static str {
    match tag {
        ColorTag::Red | ColorTag::Yellow | ColorTag::Green | ColorTag::Blue | ColorTag::Purple => tag.name().unwrap_or(""),
        ColorTag::None | ColorTag::Orange | ColorTag::Pink => "",
    }
}

/// The name of a colour tag the library has no label for: kept with the photo as its
/// `xmp:Label` text ([`lightcraft_catalog::Meta::label_text`]).
fn kept_label(tag: ColorTag) -> Option<&'static str> {
    matches!(tag, ColorTag::Orange | ColorTag::Pink).then(|| tag.name()).flatten()
}

/// The keyword that finds an orange or pink photo while the library can't show or filter those
/// colours: `Capture One|Orange`, `Capture One|Pink`.
pub(super) fn colour_keyword(tag: ColorTag) -> Option<String> {
    kept_label(tag).map(|name| format!("{KEYWORD_PARENT}|{name}"))
}

/// The photo's keywords, with its [`colour_keyword`].
fn keywords(photo: &CatalogPhoto) -> Vec<String> {
    let mut keywords = photo.keywords.clone();
    if let Some(keyword) = colour_keyword(photo.color_tag)
        && !keywords.contains(&keyword)
    {
        keywords.push(keyword);
    }
    keywords
}

/// The camera, lens and exposure the catalog records, as the catalog import's `camera` row field.
fn camera(photo: &CatalogPhoto) -> Value {
    json!({
        "make": photo.camera_make,
        "model": photo.camera_model,
        "serial": photo.camera_serial,
        "lens": photo.lens,
        "iso": photo.iso,
        "aperture": photo.aperture,
        "exposureTime": photo.shutter_seconds,
        "focalLength": photo.focal_mm,
        "exposureBias": photo.exposure_bias,
        "gps": photo.gps.map(|(latitude, longitude)| [latitude, longitude]),
    })
}

/// What the import doesn't carry into the library yet, kept with the photo's row.
fn kept(photo: &CatalogPhoto) -> Value {
    json!({
        "imageUuid": photo.image_uuid,
        "variantUuid": photo.variant_uuid,
        "variant": photo.variant_index,
        "managed": photo.managed,
        "adjusted": photo.adjusted,
        "colorTag": photo.color_tag.name(),
        "cameraMake": photo.camera_make,
        "cameraModel": photo.camera_model,
        "lens": photo.lens,
        "imported": photo.imported,
        "headline": photo.iptc.headline,
        "countryCode": photo.iptc.country_code,
        "iptc": photo.iptc.other,
        "exif": photo.exif,
        "annotated": photo.annotated,
        // as read, also what the import left out of the photo's develop settings
        "geometry": photo.geometry,
    })
}

/// The IPTC fields the library has a place for, as an XMP packet; empty when there are none.
fn iptc_packet(photo: &CatalogPhoto) -> String {
    let field = |value: &String| (!value.is_empty()).then(|| value.clone());
    let iptc = &photo.iptc;
    let meta = lightcraft_meta::Metadata {
        title: field(&iptc.title),
        caption: field(&iptc.description),
        artist: field(&iptc.creator),
        copyright: field(&iptc.copyright),
        usage_terms: field(&iptc.usage_terms),
        sublocation: field(&iptc.location),
        city: field(&iptc.city),
        state: field(&iptc.state),
        country: field(&iptc.country),
        ..Default::default()
    };
    if meta == lightcraft_meta::Metadata::default() { String::new() } else { lightcraft_meta::write_xmp(&meta, None) }
}

/// Albums, projects, groups and smart albums as the import's collection rows and album
/// memberships. A smart album whose rule LightCraft can express keeps it (`smartRules`); one whose
/// rule tests something LightCraft has no rule for holds the photos its rule selects now; one
/// whose rule can't be read or evaluated is named in a warning instead.
/// What a smart album's rule is evaluated against.
struct Selection<'a> {
    photos: &'a [CatalogPhoto],
    columns: &'a smart::Columns,
    /// The source ids of the photos the import refuses.
    refused: &'a std::collections::HashSet<i64>,
    cancel: &'a AtomicBool,
}

fn collections(
    all: &[Collection],
    selection: &Selection<'_>,
    warnings: &mut Vec<Notice>,
) -> (Vec<BTreeMap<String, Value>>, Vec<BTreeMap<String, Value>>) {
    let Selection { photos, columns, refused, cancel } = *selection;
    let row = |pairs: &[(&str, Value)]| pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect::<BTreeMap<_, _>>();
    let (mut rows, mut members) = (Vec::new(), Vec::new());
    let mut named = 0usize;
    let mut warn = |line: Notice| {
        named = named.saturating_add(1);
        if named <= MAX_NAMED {
            warnings.push(line);
        }
    };
    for collection in all {
        let name = if collection.name.is_empty() { "Untitled" } else { collection.name.as_str() };
        let mut album = row(&[
            ("id_local", json!(collection.id)),
            ("name", json!(name)),
            ("parent", json!(collection.parent.unwrap_or(0))),
            ("creationId", json!("com.adobe.ag.library.collection")),
            ("systemOnly", json!(0)),
        ]);
        let mut photos_in = collection.photos.clone();
        match collection.kind {
            CollectionKind::Album => {}
            CollectionKind::Project | CollectionKind::Group => {
                album.insert("creationId".into(), json!("com.adobe.ag.library.group"));
            }
            CollectionKind::SmartAlbum => {
                // a smart album left out still goes to the recovery archive, with its rule: as a
                // row the library skips (`systemOnly`)
                let mut left_out = |mut album: BTreeMap<String, Value>| {
                    album.insert("systemOnly".into(), json!(1));
                    album.insert("captureOneLeftOut".into(), json!(true));
                    rows.push(album);
                };
                let rule = match smart::parse(&collection.rule) {
                    Ok(rule) => rule,
                    Err(why) => {
                        warn(Notice::new(notice::SMART_LEFT_OUT).text_value("name", name).notice("why", why));
                        // as written, also one too long to be parsed: the catalog reader already
                        // bounds a value (64 MiB), and the recovery archive has a size limit of
                        // its own, which it warns about
                        album.insert("captureOneRuleText".into(), json!(collection.rule));
                        left_out(album);
                        continue;
                    }
                };
                album.insert("captureOneRule".into(), smart::archived(&rule));
                match smart::outcome(&rule, photos, columns, cancel) {
                    smart::Outcome::Smart(rules) => {
                        album.insert("smartRules".into(), json!(rules));
                        let exact = smart::exact_keywords(&rule);
                        if !exact.is_empty() {
                            album.insert("exactKeywords".into(), json!(exact));
                        }
                        // what it shows now, should the library refuse the rules; when that can't
                        // be told, the album says so rather than pass an empty one off as it
                        match smart::select(&rule, photos, columns, cancel) {
                            Ok(selected) => photos_in = selected,
                            Err(smart::Stop::Cancelled) => break,
                            Err(smart::Stop::Unread(_)) => {
                                album.insert("selectionUnknown".into(), json!(true));
                                photos_in = Vec::new();
                            }
                        }
                    }
                    smart::Outcome::Selected(selected, missing) => {
                        let imported = selected.iter().filter(|at| !refused.contains(&source_id(**at))).count();
                        warn(Notice::new(notice::SMART_AS_ALBUM).text_value("name", name).count("n", imported).notices("fields", missing));
                        photos_in = selected;
                    }
                    smart::Outcome::Cancelled => break,
                    smart::Outcome::Skipped(why) => {
                        warn(Notice::new(notice::SMART_LEFT_OUT).text_value("name", name).notice("why", why));
                        left_out(album);
                        continue;
                    }
                }
            }
        }
        rows.push(album);
        members.extend(photos_in.iter().map(|at| row(&[("collection", json!(collection.id)), ("image", json!(source_id(*at)))])));
    }
    if named > MAX_NAMED {
        warnings.push(Notice::new(notice::MORE_SMART).count("n", named - MAX_NAMED));
    }
    (rows, members)
}
