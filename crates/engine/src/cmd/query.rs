//! Read-only queries (not journaled): catalog, photos, develop state, controls, presets, albums.

use std::collections::HashMap;

use lightcraft_catalog::{Album, AlbumId, Photo, PhotoId};
use lightcraft_develop::{CONTROLS, controls};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_active};
use crate::{LibrarySource, Session};

pub fn photo_summary(p: &Photo) -> Value {
    let path = match &p.source {
        lightcraft_catalog::Source::File { path } => Some(path),
        lightcraft_catalog::Source::Demo { .. } => None,
    };
    json!({
        "id": p.id.0,
        "path": path,
        "fileName": p.file_name,
        "format": p.format,
        "kind": p.effective_kind(),
        "width": p.width,
        "height": p.height,
        "captured": p.captured,
        "rating": p.rating,
        "flag": p.flag,
        "label": p.label,
        "edited": p.is_edited(),
        "title": p.meta.title,
        "keywords": p.meta.keywords,
        "camera": p.meta.camera,
        "deleted": p.deleted,
        // when it moved to Recently Deleted; null when it is not there, or the date was not kept yet
        "deletedAt": p.deleted_at,
        "copyOf": p.copy_of.map(|c| c.0),
        "copyName": p.copy_name,
        // an undecodable raw variant, shown and edited from its embedded JPEG: why
        "previewOnly": p.preview_only,
        "previewOnlyDamaged": p.preview_only.as_deref().is_some_and(crate::files::preview_only_damaged),
    })
}

/// [`photo_summary`] for `catalog.query`, with where to submit a sample of a preview-only raw when one could
/// help (`previewOnlySample`: `{url, guidance, originalFound}`, else null; [`crate::files::raw_sample_wanted`]).
/// `originalFound` says whether the original is known to be there ([`crate::files::raw_sample_original_found`]):
/// `null` when nobody knows yet, since no query waits on a file system. Ineligible rows are never asked about.
fn query_summary(s: &Session, p: &Photo) -> Value {
    let mut v = photo_summary(p);
    v["previewOnlySample"] = if p.preview_only.as_deref().is_some_and(crate::files::raw_sample_wanted) {
        let found = crate::files::raw_sample_original_found(&p.source, &s.media.availability);
        json!({"url": crate::files::RAW_SAMPLE_URL, "guidance": crate::files::RAW_SAMPLE_GUIDANCE, "originalFound": found})
    } else {
        Value::Null
    };
    v
}

fn fuji_recipe_value(recipe: Option<&lightcraft_meta::FujiRecipe>) -> Value {
    let Some(recipe) = recipe.filter(|recipe| !recipe.rows.is_empty()) else {
        return json!({"present": false});
    };
    let lines: Vec<Value> = recipe.rows.iter().map(|row| json!({"tag": row.tag, "label": row.label, "value": row.value})).collect();
    json!({"present": true, "text": recipe.text(), "lines": lines})
}

/// Current catalog values, which can differ from embedded file metadata until explicitly written.
fn catalog_metadata(photo: &Photo) -> Vec<Value> {
    let m = &photo.meta;
    let mut rows: Vec<_> = [
        ("Title", &m.title),
        ("Caption", &m.caption),
        ("Alt Text", &m.alt_text),
        ("Extended Description", &m.extended_description),
        ("Creator", &m.creator),
        ("Copyright", &m.copyright),
        ("Rights Usage Terms", &m.usage_terms),
        ("Copyright Info URL", &m.copyright_url),
        ("Location", &m.location),
        ("City", &m.city),
        ("State / Province", &m.state),
        ("Country", &m.country),
        ("Country Code", &m.country_code),
    ]
    .into_iter()
    .filter(|(_, value)| !value.is_empty())
    .map(|(name, value)| json!({"name":name,"value":value}))
    .collect();
    if let Some((lat, lon)) = m.gps {
        rows.push(json!({"name":"GPS","value":format!("{lat:.6}, {lon:.6}")}));
    }
    if m.copyright_status != lightcraft_catalog::CopyrightStatus::Unknown {
        rows.push(json!({"name":"Copyright Status","value":m.copyright_status.label()}));
    }
    if !m.keywords.is_empty() {
        rows.push(json!({"name":"Keywords","value":m.keywords.join("; ")}));
    }
    rows
}

/// How deep [`album_json`] lists folders inside folders: a catalog that loops (an album inside
/// itself, which [`lightcraft_catalog::Catalog::repair`] puts right on load) lists no further
/// instead of overflowing the stack.
const MAX_ALBUM_DEPTH: usize = 64;

fn album_json(a: &Album, all: &[Album], counts: &HashMap<AlbumId, usize>, cat: &lightcraft_catalog::Catalog, depth: usize) -> Value {
    let children: Vec<Value> = if depth < MAX_ALBUM_DEPTH {
        all.iter().filter(|c| c.parent == Some(a.id)).map(|c| album_json(c, all, counts, cat, depth + 1)).collect()
    } else {
        Vec::new()
    };
    let mut v = json!({
        "id": a.id.0,
        "name": a.name,
        "folder": a.folder,
        // (the tally leaves folders out: the sidebar shows them none; an agent is told their photos' number)
        "count": counts.get(&a.id).copied().unwrap_or(0),
        "cover": a.cover.map(|c| c.0),
        "children": children,
    });
    if let Some(rules) = &a.smart {
        v["smart"] = json!(true);
        v["rules"] = serde_json::to_value(rules).unwrap_or_default();
        v["rulesText"] = json!(rules.describe_with(cat));
        // rules that no longer check (an album they test was deleted…), as `rule 1: …`
        v["problems"] = json!(cat.smart_album_problems(a.id).iter().map(ToString::to_string).collect::<Vec<_>>());
    }
    v
}

/// Adds `missing: true` to a reported profile setting (`{id, amount, …}`) whose profile can't be rendered with
/// ([`Session::profile_is_missing`]), so a script can tell it from a profile that applies.
fn mark_missing_profile(s: &Session, profile: Option<&mut Value>) {
    if let Some(o) = profile.and_then(Value::as_object_mut)
        && o.get("id").and_then(Value::as_str).is_some_and(|id| s.profile_is_missing(id))
    {
        o.insert("missing".into(), json!(true));
    }
}

/// The photo a query is about: `id` when given (which must be in the library), else the active one.
fn photo_arg(s: &Session, p: &Value, c: &str) -> crate::Result<PhotoId> {
    match super::photo_id(p, c)? {
        Some(id) if s.catalog.photo(id).is_some() => Ok(id),
        Some(id) => Err(bad(c, format!("no such photo {}", id.0))),
        None => s.active().ok_or_else(|| bad(c, "no photo")),
    }
}

/// The All Metadata rows of a video whose file can't be read: what its catalog record holds.
fn recorded_video_rows(ph: &lightcraft_catalog::Photo) -> Vec<Value> {
    let mut rows: Vec<(&str, &str, String)> = Vec::new();
    if let Some(d) = ph.duration.filter(|d| d.is_finite()) {
        rows.push(("Video", "Duration", format!("{d:.2} s")));
    }
    // A record without dimensions (a clip imported from a container that named none) has no
    // Width or Height row: 0 is not a size.
    if ph.width > 0 {
        rows.push(("Video", "Width", ph.width.to_string()));
    }
    if ph.height > 0 {
        rows.push(("Video", "Height", ph.height.to_string()));
    }
    if let Some(c) = &ph.captured {
        rows.push(("Video", "Created", c.clone()));
    }
    if !ph.meta.camera.is_empty() {
        rows.push(("Video", "Camera", ph.meta.camera.clone()));
    }
    // What import read from the clip's XMP: the place it names and its coordinates, a fixed
    // handful of rows, never the whole packet.
    if let Some((lat, lon)) = ph.meta.gps {
        rows.push(("GPS", "Latitude", format!("{lat:.6}")));
        rows.push(("GPS", "Longitude", format!("{lon:.6}")));
    }
    for (name, value) in [("Location", &ph.meta.location), ("City", &ph.meta.city), ("State", &ph.meta.state), ("Country", &ph.meta.country)] {
        if !value.is_empty() {
            rows.push(("Location", name, value.clone()));
        }
    }
    rows.into_iter().map(|(group, name, value)| json!({"group": group, "tag": 0, "name": name, "value": value})).collect()
}

/// The All Metadata rows of a video, from its metadata boxes ([`crate::files::read_video_metadata_file`]):
/// the movie header, then what its QuickTime / mdta atoms and embedded XMP say about the camera and place.
fn video_metadata_rows(boxes: &[u8]) -> Vec<Value> {
    let mut md = lightcraft_meta::extract(boxes);
    let video = lightcraft_meta::probe_video(boxes);
    if let Some(v) = &video {
        md.fill_missing(&v.metadata);
    }
    let mut rows: Vec<(&str, &str, String)> = Vec::new();
    if let Some(v) = &video {
        if let Some(d) = v.duration {
            rows.push(("Video", "Duration", format!("{d:.2} s")));
        }
        if v.width > 0 {
            rows.push(("Video", "Width", v.width.to_string()));
        }
        if v.height > 0 {
            rows.push(("Video", "Height", v.height.to_string()));
        }
        if let Some(o) = v.orientation {
            let label = match o {
                lightcraft_meta::Orientation::Normal => "Horizontal (normal)".to_string(),
                lightcraft_meta::Orientation::Rotate90 => "Rotated 90° CW".to_string(),
                lightcraft_meta::Orientation::Rotate180 => "Rotated 180°".to_string(),
                lightcraft_meta::Orientation::Rotate270 => "Rotated 90° CCW".to_string(),
                other => format!("{other:?}"),
            };
            rows.push(("Video", "Orientation", label));
        }
    }
    let captured = md.capture_time.as_ref().map(lightcraft_meta::DateTime::to_iso).or_else(|| video.as_ref().and_then(|v| v.captured.clone()));
    if let Some(c) = captured {
        rows.push(("Video", "Created", c));
    }
    for (name, value) in [("Make", &md.make), ("Model", &md.model), ("Software", &md.software)] {
        if let Some(v) = value {
            rows.push(("Camera", name, v.clone()));
        }
    }
    if let Some(g) = &md.gps {
        rows.push(("GPS", "Latitude", format!("{:.6}", g.latitude)));
        rows.push(("GPS", "Longitude", format!("{:.6}", g.longitude)));
        if let Some(a) = g.altitude {
            rows.push(("GPS", "Altitude", format!("{a:.1} m")));
        }
    }
    rows.into_iter().map(|(group, name, value)| json!({"group": group, "tag": 0, "name": name, "value": value})).collect()
}

/// What the scope queries are asked for.
struct ScopeQuery {
    area: Option<crate::scope::ScopeArea>,
    /// The sRGB render they measure, its long edge `size` (64..=2048, 512 unless given).
    image: lightcraft_raster::Rgba8,
    /// A point to read, as fractions of the cropped photo's width and height.
    at: Option<[f32; 2]>,
    /// Whether the cell counts are wanted too.
    cells: bool,
    /// The colour space the render is in and the scope measures.
    space: lightcraft_pipeline::OutputSpace,
}

impl ScopeQuery {
    /// The point uses photo coordinates, as in the pixel readout. A point outside the area
    /// has no marker on the scope and no colour here (`None`, so the command's `at` is null); the pixel
    /// readout reads the whole photo on its own.
    fn sample(&self, at: [f32; 2]) -> Option<[u8; 3]> {
        if let Some(area) = self.area {
            area.relative(at)?;
        }
        lightcraft_raster::scope::color_at(&self.image, at)
    }
}

/// A scope query's `space`: sRGB unless given as srgb, displayP3, adobeRgb or rec2020.
fn scope_space_arg(p: &Value, cmd: &str) -> crate::Result<lightcraft_pipeline::OutputSpace> {
    use lightcraft_pipeline::OutputSpace;
    let wrong = || bad(cmd, "`space` must be srgb, displayP3, adobeRgb or rec2020");
    match p.get("space").filter(|v| !v.is_null()) {
        None => Ok(OutputSpace::Srgb),
        Some(v) => v.as_str().and_then(OutputSpace::parse).filter(|s| *s != OutputSpace::ProPhoto).ok_or_else(wrong),
    }
}

/// Read a scope query's `id`, `size`, `at`, `cells` and `space` and render the photo for it.
fn scope_query(s: &mut Session, p: &Value, cmd: &str) -> crate::Result<ScopeQuery> {
    if !p.is_object() {
        return Err(bad(cmd, "parameters must be an object"));
    }
    let id = photo_arg(s, p, cmd)?;
    let size = match p.get("size").filter(|v| !v.is_null()) {
        None => 512,
        Some(_) => super::index_req(p, "size", cmd)
            .ok()
            .filter(|n| (64..=2048).contains(n))
            .ok_or_else(|| bad(cmd, "`size` must be a whole number from 64 to 2048"))?,
    };
    let at = match p.get("at").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => match v.as_array().map(Vec::as_slice) {
            Some([x, y]) => match (x.as_f64(), y.as_f64()) {
                (Some(x), Some(y)) if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => Some([x as f32, y as f32]),
                _ => return Err(bad(cmd, "`at` must be [x, y], each from 0 to 1")),
            },
            _ => return Err(bad(cmd, "`at` must be [x, y], each from 0 to 1")),
        },
    };
    let cells = match p.get("cells").filter(|v| !v.is_null()) {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| bad(cmd, "`cells` must be true or false"))?,
    };
    let space = scope_space_arg(p, cmd)?;
    let area = crate::scope::ScopeArea::parse(&p["area"]).map_err(|e| bad(cmd, e))?;
    // (not through `render_now`, which also records what the decode learned in the catalog: a
    // read changes nothing, and keeps the decoded file only when that leaves nothing unlearned)
    let job = s.render_job(id, size, size, false, true).ok_or_else(|| bad(cmd, "no such photo"))?.with_space(space);
    let result = job.run();
    s.cache_source_read_only(&result);
    let rendered = result.rendered.map_err(|e| bad(cmd, e))?;
    Ok(ScopeQuery { image: rendered.image, area, at, cells, space })
}

fn lab_histogram(s: &mut Session, p: &Value) -> crate::Result<Value> {
    const CMD: &str = "photo.labHistogram";
    if let Some(key) = ["area", "at", "cells"].into_iter().find(|key| p.get(key).is_some_and(|v| !v.is_null())) {
        return Err(bad(CMD, format!("`{key}` is not a parameter of this command")));
    }
    let ScopeQuery { image, space, .. } = scope_query(s, p, CMD)?;
    let h = lightcraft_raster::scope::LabHistogram::of(&image, &space.scope_space());
    Ok(json!({"space":space.id(),"white":"D65","total":h.total,"l":&h.l[..],"a":&h.a[..],"b":&h.b[..]}))
}

/// `photo.vectorscope`: render the photo small and measure it ([`lightcraft_raster::scope`]).
fn vectorscope(s: &mut Session, p: &Value) -> crate::Result<Value> {
    use lightcraft_raster::scope::{SkinTones, Vectorscope, chroma_in, hue_degrees};
    const CMD: &str = "photo.vectorscope";
    let query = scope_query(s, p, CMD)?;
    let ScopeQuery { ref image, area, at, cells, space } = query;
    let scope_space = space.scope_space();
    let crop = area.map(|a| a.crop(image));
    let scope = Vectorscope::of(crop.as_ref().unwrap_or(image), &scope_space);
    let mut out = json!({
        "space": space.id(),
        "total": scope.total,
        "peak": scope.peak(),
        "skinShare": scope.skin_share(),
        "reach": Vectorscope::REACH,
        "skinTones": {
            "centerDegrees": SkinTones::center_in(&scope_space),
            "halfWidthDegrees": SkinTones::HALF_WIDTH,
            "minChroma": SkinTones::MIN_CHROMA,
            "maxChroma": SkinTones::MAX_CHROMA,
        },
    });
    if let Some(area) = area {
        out["area"] = json!(area);
    }
    if let Some(at) = at {
        out["at"] = query.sample(at).map_or(Value::Null, |rgb| {
            let c = chroma_in(rgb, &scope_space);
            // (hsl, hsb and Lab are of the colour as sRGB shows it)
            let unit = scope_space.to_srgb8(rgb).map(|v| f32::from(v) / 255.0);
            json!({
                "rgb": rgb,
                "hsl": lightcraft_color::perceptual::rgb_to_hsl(unit),
                "hsb": lightcraft_color::perceptual::rgb_to_hsv(unit),
                "lab": lightcraft_color::perceptual::srgb_to_cielab(unit),
                "cb": c[0],
                "cr": c[1],
                "hueDegrees": hue_degrees(c),
                "inSkinRange": SkinTones::contains_in(c, &scope_space),
            })
        });
    }
    if cells {
        out["gridSize"] = json!(scope.size);
        out["counts"] = json!(scope.counts);
    }
    Ok(out)
}

/// `photo.waveform`: render the photo small and measure its luma waveform ([`lightcraft_raster::scope::Waveform`]).
fn waveform(s: &mut Session, p: &Value) -> crate::Result<Value> {
    use lightcraft_raster::scope::{Waveform, luma_in};
    const CMD: &str = "photo.waveform";
    let query = scope_query(s, p, CMD)?;
    let ScopeQuery { ref image, area, at, cells, space } = query;
    let scope_space = space.scope_space();
    let crop = area.map(|a| a.crop(image));
    let scope = Waveform::of(crop.as_ref().unwrap_or(image), &scope_space);
    let mut out = json!({
        "space": space.id(),
        "total": scope.luma.total,
        "peak": scope.luma.peak(),
        "clippedWhite": scope.luma.clipped_high,
        "clippedBlack": scope.luma.clipped_low,
        "columns": scope.luma.columns,
        "levels": scope.luma.levels,
        "low": scope.luma.low,
        "high": scope.luma.high,
    });
    if let Some(area) = area {
        out["area"] = json!(area);
    }
    if let Some(at) = at {
        out["at"] = query.sample(at).map_or(Value::Null, |rgb| json!({"rgb": rgb, "luma": luma_in(rgb, &scope_space)}));
    }
    for (name, grid) in [("red", &scope.red), ("green", &scope.green), ("blue", &scope.blue)] {
        out[name] = json!({
            "peak": grid.peak(),
            "clippedHigh": grid.clipped_high,
            "clippedLow": grid.clipped_low,
            "low": grid.low,
            "high": grid.high,
        });
        if cells {
            out[name]["counts"] = json!(grid.counts);
        }
    }
    if cells {
        out["counts"] = json!(scope.luma.counts);
    }
    Ok(out)
}

// Catalog queries also run in the 32-bit web build. A narrowing cast wraps
// an out-of-range offset to zero, returning the first page instead of no photos.
fn pagination_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// The answer of `app.gpu`. A device still being created is started in the background (once). With
/// `wait` the answer waits for it, up to 15 s; without it, or when the device is not there by then, the
/// answer says nothing is known yet (`available`, `adapter` and `reason` null), and no status read goes
/// on to create the device or wait for the thread that is creating it. With GPU rendering off the answer
/// is known at once.
pub fn gpu_status(wait: bool) -> Value {
    let on = lightcraft_gpu::enabled();
    if !wait && !on && !lightcraft_gpu::ready() {
        // off (preference, environment): known at once, and asking the adapter would create the device
        return json!({
            "enabled": false,
            "available": false,
            "adapter": null,
            "reason": lightcraft_gpu::unavailable_reason(),
            "lastFallback": lightcraft_gpu::last_fallback(),
        });
    }
    if on && !lightcraft_gpu::ready() {
        // the window's device may only be offered, and nothing has asked for it yet
        lightcraft_gpu::warm_up();
        let settled = wait && lightcraft_gpu::wait_warm_up(std::time::Duration::from_secs(15));
        if !settled && !lightcraft_gpu::ready() {
            // turned away while another device's creation, given up on, is still in the driver: not
            // starting, and the reason is known
            let refused = lightcraft_gpu::creation_refused();
            return json!({
                "enabled": on,
                "available": refused.as_ref().map(|_| false),
                "adapter": null,
                "reason": refused,
                "lastFallback": lightcraft_gpu::last_fallback(),
            });
        }
    }
    // `available` and `reason` from one look at a late render, so they agree; `in_use` first, which
    // may settle the device
    let in_use = lightcraft_gpu::in_use();
    let reason = lightcraft_gpu::unavailable_reason();
    json!({
        "enabled": lightcraft_gpu::enabled(),
        "available": in_use && reason.is_none(),
        "adapter": lightcraft_gpu::adapter_name(),
        "reason": reason,
        "lastFallback": lightcraft_gpu::last_fallback(),
    })
}

/// The query commands.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "catalog.query", "Query Photos", [], None, "{filter?: Filter, sort?: Sort, offset?, limit?} — omit filter to list the current view; omit sort to use the current library.sort", always, |s, p| {
            let mut tests_missing = false;
            let ids = if p.get("filter").is_some() || p.get("sort").is_some() {
                let f = p.get("filter").map(|f| super::filters::command_filter("catalog.query", f, None)).transpose()?.unwrap_or_default();
                let so = p.get("sort").map(|f| serde_json::from_value(f.clone())).transpose().map_err(|e| bad("catalog.query", e.to_string()))?.unwrap_or_else(|| s.chosen_sort());
                tests_missing = lightcraft_catalog::Filter::tests_missing_metadata(&f);
                if tests_missing && let Some(rules) = &f.rule_set && let Some(problem) = rules.check(&s.catalog).first() {
                    return Err(bad("catalog.query", problem.to_string()));
                }
                s.catalog.query(&f, &so)
            } else {
                s.visible_cloned()
            };
            let off = pagination_usize(p.get("offset").and_then(Value::as_u64).unwrap_or(0));
            let lim = pagination_usize(p.get("limit").and_then(Value::as_u64).unwrap_or(200));
            let items: Vec<Value> = ids.iter().skip(off).take(lim).filter_map(|id| s.catalog.photo(*id)).map(|p| query_summary(s, p)).collect();
            let mut page = json!({"total": ids.len(), "photos": items});
            // Confirm this predicate on the page itself. A client can reconnect to
            // a window that ignores the filter between two successive calls.
            if tests_missing {
                page["missingMetadataApplied"] = json!(true);
            }
            Ok(page)
        }),
        cmd!(read "catalog.stats", "Catalog Statistics", [], None, "{}", always, |s, _| {
            let all: Vec<_> = s.catalog.photos().filter(|p| p.in_library()).collect();
            Ok(json!({
                "photos": all.len(),
                "edited": all.iter().filter(|p| p.is_edited()).count(),
                "picks": all.iter().filter(|p| p.flag == lightcraft_catalog::Flag::Pick).count(),
                "rejects": all.iter().filter(|p| p.flag == lightcraft_catalog::Flag::Reject).count(),
                "deleted": s.catalog.photos().filter(|p| p.deleted).count(),
                "albums": s.catalog.albums().filter(|a| !a.folder).count(),
                "byDate": s.catalog.date_groups(),
                "keywords": s.catalog.keywords(),
            }))
        }),
        cmd!(read "library.state", "Library State", [], None, "{}", always, |s, _| {
            let label = match (s.source, s.library_folder.as_deref()) {
                (LibrarySource::LibraryFolder, Some(path)) => lightcraft_catalog::folders::folder_label(path),
                _ => s.source.label(&s.catalog),
            };
            let (generation, visible) = s.visible_shared();
            let n = visible.len();
            let hidden = s.hidden_in_view();
            // counted from 1, as the bottom bar shows it
            let position = s.selection.active.and_then(|id| s.visible_position(generation, &visible, id)).map(|at| at + 1);
            Ok(json!({
                "source": s.source,
                "libraryFolder": s.library_folder.as_ref().filter(|_| s.source == LibrarySource::LibraryFolder),
                "sourceLabel": label,
                "filter": s.filter,
                "sort": s.chosen_sort(),
                "selection": s.selection,
                "visibleCount": n,
                "activePosition": position,
                "hiddenInView": hidden,
                "activeMask": s.active_mask,
                "activeSpot": s.active_spot,
                "undo": s.undo.last().map(|u| crate::undo_label_text(&u.label).to_string()),
                "redo": s.redo.last().map(|u| crate::undo_label_text(&u.label).to_string()),
                "clipboard": s.clipboard.is_some(),
            }))
        }),
        cmd!(read "photo.allMetadata", "All Metadata", [], None, "{id?} → {catalog: [{name, value}], exif: [{group, tag, name, value}], xmp: [{name, value}], note?} — the values saved in the catalog, every EXIF / TIFF / GPS tag of the file and its XMP properties; a file that can't be read gives the catalog values and a note", always, |s, p| {
            let id = photo_arg(s, p, "photo.allMetadata")?;
            let ph = s.catalog.photo(id).ok_or_else(|| super::bad("photo.allMetadata", "no such photo"))?.clone();
            let catalog=catalog_metadata(&ph);
            let lightcraft_catalog::Source::File { path } = &ph.source else {
                return Ok(json!({"catalog":catalog,"exif": [], "xmp": [], "note": "a generated demo photo has no file"}));
            };
            // Read only the metadata boxes of a video, even when a whole-file loader is available.
            let (bytes, exif) = if ph.is_video() {
                match crate::files::read_video_metadata_file(path) {
                    Ok(boxes) => {
                        let rows = video_metadata_rows(&boxes);
                        (boxes, rows)
                    }
                    Err(e) => return Ok(json!({"catalog": catalog, "exif": recorded_video_rows(&ph), "xmp": [], "note": format!("the clip's file can't be read: {e}; showing what the library recorded")})),
                }
            } else {
                let bytes = match match &s.media.file_bytes {
                    Some(r) => r(path),
                    None => std::fs::read(path).map_err(|e| format!("{path}: {e}")),
                } {
                    Ok(bytes) => bytes,
                    // what LightCraft saved is still worth showing when the original is offline or gone
                    Err(e) => return Ok(json!({"catalog": catalog, "exif": [], "xmp": [], "note": format!("the file can't be read: {e}")})),
                };
                let exif: Vec<Value> = lightcraft_meta::file_tag_rows(&bytes)
                    .into_iter()
                    .map(|r| json!({"group": r.group, "tag": r.tag, "name": r.name, "value": r.value}))
                    .collect();
                (bytes, exif)
            };
            // Keep sidecar precedence; reuse the loaded bytes for embedded XMP.
            let packet = match s.sidecar_lookup(ph.id).find(path) {
                Some(sc) => std::fs::read_to_string(sc).ok(),
                None => lightcraft_meta::embedded(&bytes).xmp,
            };
            let xmp: Vec<Value> = packet
                .and_then(|x| lightcraft_meta::parse_xmp(&x).ok())
                .map(|d| {
                    let ours = |k: &str| k.starts_with("lc:") || k.starts_with("lcKeep:");
                    d.properties.into_iter().filter(|(k, _)| !ours(k)).map(|(k, v)| json!({"name": k, "value": v.join("; ")})).collect()
                })
                .unwrap_or_default();
            Ok(json!({"catalog":catalog,"exif":exif,"xmp":xmp}))
        }),
        cmd!(read "photo.fujiRecipe", "Fujifilm Recipe", [], None, "{id?} → {present, text, lines: [{tag, label, value}]} — in-camera film settings from a Fujifilm MakerNote, or present: false", always, |s, p| {
            let id = photo_arg(s, p, "photo.fujiRecipe")?;
            let ph = s.catalog.photo(id).ok_or_else(|| super::bad("photo.fujiRecipe", "no such photo"))?.clone();
            // import and reload already stored this; don't open the file again
            if ph.meta.fuji_recipe_known || ph.meta.fuji_recipe.as_ref().is_some_and(|r| !r.rows.is_empty()) {
                return Ok(fuji_recipe_value(ph.meta.fuji_recipe.as_ref()));
            }
            let lightcraft_catalog::Source::File { path } = &ph.source else {
                return Ok(json!({"present": false}));
            };
            if !ph.meta.fuji_recipe_recheck && !lightcraft_meta::might_hold_fuji_recipe(&ph.meta.camera, &ph.format, &ph.file_name) {
                return Ok(json!({"present": false}));
            }
            let recipe = if let Some(read) = &s.media.file_bytes {
                let bytes = read(path).map_err(|e| super::bad("photo.fujiRecipe", e))?;
                lightcraft_meta::recipe_from_bytes(&bytes)
            } else {
                lightcraft_meta::read_recipe_file(std::path::Path::new(path)).map_err(|e| super::bad("photo.fujiRecipe", e))?
            };
            Ok(fuji_recipe_value(recipe.as_ref()))
        }),
        cmd!(
            read "photo.vectorscope",
            "Vectorscope",
            [],
            None,
            "{id?, size?: 512, area?: [left, top, right, bottom] (0 to 1), at?: [x, y], cells?: false, space?: \"srgb\"} → {space, area?, total, peak, skinShare, reach, skinTones: {centerDegrees, halfWidthDegrees, minChroma, maxChroma}, at?: {rgb, hsl, hsb, lab, cb, cr, hueDegrees, inSkinRange}, gridSize?, counts?} — the photo's colors on the BT.709 Cb/Cr plane, as the Vectorscope under the Histogram plots them (unmagnified), measured on a render whose long edge is `size` (64..=2048) in the color space `space` (srgb, displayP3, adobeRgb or rec2020; sRGB unless given; echoed back), with that space's own luma weights for Cb/Cr and its skin tone band (`skinTones.centerDegrees` is where the band sits in that space). The render has the photo's stored edits: unlike the panel, it does not follow soft proofing or grading wheels hidden for a moment, and `at` reads this render (`rgb` is encoded in `space`). `skinShare` is the fraction of its colorful pixels in the skin tone range. With `area` (fractions of the cropped photo's width and height, left and top before right and bottom; echoed back as `area`) only the pixels the rectangle touches are counted, so `total`, `peak`, `skinShare` and the cells are of that part, not the whole cropped photo. `at` (0..1 across and down the cropped photo, whatever `area` is) reads the color there, as hovering the photo shows it in the pixel readout and on the scope, and is null for a point outside `area`: `rgb` 0..255, `hsl` and `hsb` as [degrees, 0..1, 0..1], `lab` CIE L*a*b* (D65). `cells: true` adds the `gridSize` × `gridSize` grid of counts, row 0 at the top (+Cr)",
            always,
            vectorscope
        ),
        cmd!(
            read "photo.labHistogram",
            "Lab Histogram",
            [],
            None,
            "{id?, size?: 512, space?: \"srgb\"} → {space, white, total, l, a, b}. Sample a render of the photo with its stored edits, decoding the file when needed. Uses the chosen scope space, converted to sRGB as in Pixel Values. CIE Lab with D65 white. Without the window's soft proofing or hidden color grading wheels, which the Edit panel's Lab histogram applies. Counts at integer values of L* (0 to 100) and a*, b* (−128 to 127, neutral at index 128).",
            always,
            lab_histogram
        ),
        cmd!(
            read "photo.waveform",
            "Waveform",
            [],
            None,
            "{id?, size?: 512, area?: [left, top, right, bottom] (0 to 1), at?: [x, y], cells?: false, space?: \"srgb\"} → {space, area?, total, peak, clippedWhite, clippedBlack, columns, levels, low, high, red, green, blue: {peak, clippedHigh, clippedLow, low, high, counts?}, at?: {rgb, luma}, counts?} — the photo's brightness against position across it, as the Waveform under the Histogram plots it: luma of the values encoded in `space` (srgb, displayP3, adobeRgb or rec2020; sRGB unless given; echoed back; BT.709 weights for sRGB, the space's own for the others; 0..1, 0 dark), counted in `columns` strips across the cropped photo (256, or one per pixel column of a narrower render; with `area` (fractions of the cropped photo's width and height, left and top before right and bottom; echoed back as `area`), across the selected rectangle only, and every count, `total` and `peak` is of the pixels it touches) and `levels` (256) brightness levels, measured on a render in that space whose long edge is `size` (64..=2048). The render has the photo's stored edits: unlike the panel, it does not follow soft proofing or grading wheels hidden for a moment, and `at` reads this render. `total` is the pixels counted, `peak` the highest count of any cell, `clippedWhite` and `clippedBlack` the pixels that are pure white (all channels 255) and pure black (all 0). `low` and `high` are each column's darkest and brightest luma (null for a column with no pixels). `red`, `green` and `blue` count each channel's value in `space` (0..1) the same way, in the same strips and levels: `clippedHigh` is the pixels with that channel at 255 and `clippedLow` those at 0, whatever the other channels hold; `peak`, `low` and `high` are as above. `at` (0..1 across and down the cropped photo, whatever `area` is) reads the color there, as hovering the photo shows it, and is null for a point outside `area`: `rgb` 0..255 and its `luma` 0..1. `cells: true` adds `counts`, `levels` × `columns` of them, row 0 at the top (luma 1) and row `levels - 1` at the bottom, row-major (and each channel's own `counts` the same way)",
            always,
            waveform
        ),
        cmd!(read "albums.list", "List Albums", [], None, "{}", always, |s, _| {
            let all: Vec<Album> = s.catalog.albums().cloned().collect();
            // every album but the folders counted in one pass, so a smart album tested by others is worked out once
            // (a folder's photos are counted on their own, as the whole count leaves folders out)
            let mut counts = lightcraft_catalog::tally::AlbumTally::of(&s.catalog).counts().clone();
            // the folders' too, all in one pass over the photos rather than one pass per folder
            counts.extend(s.catalog.folder_counts());
            Ok(Value::Array(all.iter().filter(|a| a.parent.is_none()).map(|a| album_json(a, &all, &counts, &s.catalog, 0)).collect()))
        }),
        cmd!(read "photo.inspect", "Inspect Photo", [], None, "{id?} → the photo, its albums, history and stack; `deleted_at`: when a photo in Recently Deleted was moved there (absent for one moved there before the date was kept); `appliedMasks`: the ids of the masks whose adjustments its renders apply (also one whose selection is not made yet), and `maxMasks`: the most there can be at its size (null while its size is unknown, and then `appliedMasks` lists every visible mask with components and says nothing about the limit); a visible mask with components that is not in `appliedMasks` is past that and its adjustments are left out, though Lens Blur can still use it as its `focus_mask` (an export enlarged past the photo's own size can apply fewer, and the preview of a built-in demo photo, drawn afresh at its size, can apply a mask that is not in `appliedMasks`); `develop.profile.missing: true` as in develop.get", always, |s, p| {
            let id = photo_arg(s, p, "photo.inspect")?;
            let ph = s.catalog.photo(id).ok_or_else(|| bad("photo.inspect", "no such photo"))?;
            let mut v = serde_json::to_value(ph.as_ref()).unwrap_or_default();
            mark_missing_profile(s, v.pointer_mut("/develop/profile"));
            v["albums"] = json!(s.catalog.albums_of(id).iter().map(|a| a.0).collect::<Vec<_>>());
            v["history"] = json!(ph.history.iter().map(|h| h.label.clone()).collect::<Vec<_>>());
            if let Some(st) = s.catalog.stack_of(id) {
                v["stack"] = json!({
                    "id": st.id.0,
                    "photos": st.photos.iter().map(|p| p.0).collect::<Vec<_>>(),
                    "position": st.position(id),
                    "collapsed": st.collapsed,
                });
            }
            Ok(super::masks::with_mask_limit(s, id, v))
        }),
        cmd!(read "develop.get", "Get Develop Settings", [], None, "{id?} → the photo's develop settings; `process` is the rendering process they are interpreted by (see develop.updateProcess); `profile.missing: true` when the profile it names can't be rendered with (deleted, or its file missing or damaged): the photo renders without it", always, |s, p| {
            let id = photo_arg(s, p, "develop.get")?;
            Ok(s.develop_of(id)
                .map(|d| {
                    let mut v = d.to_json();
                    // saved settings leave V1 out (`ProcessVersion::is_legacy`); here it is always stated
                    if let Some(o) = v.as_object_mut() {
                        o.insert("process".into(), json!(d.process));
                        o.insert("infrared".into(), json!(d.infrared));
                    }
                    mark_missing_profile(s, v.pointer_mut("/profile"));
                    v
                })
                .unwrap_or(Value::Null))
        }),
        cmd!(read "develop.controls", "List Develop Controls", [], None, "{section?} — every slider with range, default and current value", always, |s, p| {
            let d = s.active().and_then(|id| s.develop_of(id)).unwrap_or_default();
            let sec = p.get("section").and_then(|v| serde_json::from_value::<lightcraft_develop::Section>(v.clone()).ok());
            Ok(Value::Array(
                CONTROLS
                    .iter()
                    .filter(|c| sec.is_none_or(|x| x == c.section))
                    .map(|c| {
                        let mut v = serde_json::to_value(c).unwrap_or_default();
                        v["value"] = json!(super::develop::shown_value(&d, c.id));
                        v
                    })
                    // indexed controls of the list elements that exist (`pointColor.0.hueShift`, …)
                    .chain(controls::indexed_instances(&d).into_iter().filter(|(_, c)| sec.is_none_or(|x| x == c.section)).map(|(id, c)| {
                        let mut v = serde_json::to_value(c).unwrap_or_default();
                        v["value"] = json!(controls::get(&d, &id));
                        v["id"] = json!(id);
                        v
                    }))
                    .collect(),
            ))
        }),
        cmd!(read "presets.list", "List Presets", [], None, "{}", always, |s, _| {
            Ok(Value::Array(s.presets.iter().map(|p| json!({"id": p.id, "name": p.name, "group": p.group, "favorite": p.favorite, "builtin": p.builtin})).collect()))
        }),
        cmd!(read "profiles.list", "List Profiles", [], None, "{} — every profile (built-in, then measured camera looks with their camera model, then imported LUTs and XMP profiles marked `imported`; colorTable: supported | notSupported | missing | unreadable for an XMP profile with a colour table, tableError, curveAssumed, cameraModel, and all of it in words as note) with its group and favourite flag", always, |s, _| {
            let favorite = |id: &str| s.profile_favorites.iter().any(|f| f == id);
            let builtin = crate::presets::PROFILES.iter().map(|p| json!({"id": p.id, "name": p.name, "group": p.group, "favorite": favorite(p.id)}));
            let looks = crate::camera_looks::all().iter().map(|l| {
                json!({"id": l.id, "name": l.name, "group": l.group, "favorite": favorite(&l.id), "camera": l.model, "description": l.description})
            });
            // imported LUT profiles too (#618), marked as in `profiles.menu`
            // (a profile read from XMP with a colour table says whether it is used: `colorTable`)
            let imported = s.lut_profiles.iter().map(|p| {
                let mut v = json!({"id": p.id, "name": p.name, "group": p.group, "favorite": favorite(&p.id), "imported": true});
                p.report_fields_in(&mut v, &s.media.imported_profiles);
                v
            });
            Ok(Value::Array(builtin.chain(looks).chain(imported).collect()))
        }),
        cmd!(read "profiles.menu", "Profile Menu", [], None, "{} — favourites, recent (newest first) and groups; notice explains when the active photo needs its offline original to render its measured look", always, |s, _| Ok(s.profile_menu())),
        cmd!(read "history.list", "List History", [], None, "{id?} — returns {history: labels oldest first, cursor: index of the step the settings are at (later steps can be returned to), versions}", has_active, |s, p| {
            let id = photo_arg(s, p, "history.list")?;
            let ph = s.catalog.photo(id).ok_or_else(|| bad("history.list", "no such photo"))?;
            Ok(json!({
                "history": ph.history.iter().map(|h| h.label.clone()).collect::<Vec<_>>(),
                "cursor": ph.history_index(),
                "versions": ph.versions.iter().map(|v| json!({"name": v.name, "created": v.created})).collect::<Vec<_>>(),
            }))
        }),
        cmd!(query "app.gpu", "GPU Rendering", [], None, "{enabled?: bool, wait?: bool} — allow/forbid GPU rendering (CPU fallback; LIGHTCRAFT_GPU=0 forbids it for the process); returns {enabled, available, adapter, reason (why the GPU is off), lastFallback (latest render redone on the CPU, and why)}. wait: false never waits for a device still being created (available, adapter and reason are then null and the device is created in the background; with GPU rendering off they say so at once). Otherwise it starts the device when none exists yet and waits for it (up to 15 s; a device not there by then is answered like wait: false)", always, |s, p| {
            if let Some(on) = p.get("enabled").and_then(Value::as_bool) {
                super::face_detect::set_gpu_rendering(s, on);
            }
            Ok(gpu_status(p.get("wait").and_then(Value::as_bool) != Some(false)))
        }),
        cmd!(read "library.memory", "Memory Usage", [], None, "{} — bytes held by each cache (decoded sources, rendered previews, GPU buffers; heap when instrumented), and the catalog's photo records beside them", always, |s, _| {
            Ok(serde_json::to_value(s.memory_report()).unwrap_or_default())
        }),
        cmd!(query "app.memoryBudget", "Memory Budget", [], None, "{mb?: number|null} — the process's memory budget shared by the caches, in MB; returns the memory report. Missing or null: report only. 0: automatic, which is LIGHTCRAFT_MEMORY_MB when that is set to 64 or more, else a quarter of the lower of RAM and the cgroup or Windows job memory limit, at most 1536 MB (under a small limit it can be below 64 MB). 64..1048576: that many MB. Any other value is refused", always, |s, p| {
            // missing or null: the report only; anything else must be 0 or a number in range (issue #3706)
            if let Some(v) = p.get("mb").filter(|v| !v.is_null()) {
                let refused = || bad("app.memoryBudget", "`mb` must be 0 for the automatic budget (which can be below 64 MB), a number of megabytes from 64 to 1048576, or null");
                let mb = v.as_f64().ok_or_else(refused)?;
                if mb == 0.0 {
                    s.reset_memory_budget();
                } else if (64.0..=1_048_576.0).contains(&mb) {
                    s.set_memory_budget((mb * 1048576.0) as usize);
                } else {
                    return Err(refused());
                }
            }
            Ok(serde_json::to_value(s.memory_report()).unwrap_or_default())
        }),
        cmd!(query "app.hotPixelLimit", "Hot Pixel Limit", [], None, "{percent?: number} — Remove Hot Pixels leaves a raw alone when more than this share of its photosites would be replaced (0.001..100 %, default 0.2 %; real light it keeps doesn't count); returns {percent, default}", always, |s, p| {
            if let Some(v) = p.get("percent").filter(|v| !v.is_null()) {
                let Some(percent) = v.as_f64().filter(|x| (0.001..=100.0).contains(x)) else {
                    return Err(bad("app.hotPixelLimit", "percent must be a number in 0.001..100"));
                };
                // (the default as an `f32` from the app's settings, 0.2000000029…, is the default: its keys stay)
                let default = lightcraft_raw::HOT_PIXEL_MAX_SHARE;
                let share = if (percent / 100.0 / default - 1.0).abs() < 1e-6 { default } else { percent / 100.0 };
                if crate::files::set_hot_pixel_limit(share) {
                    // decoded with the old limit, and their render keys change
                    s.media.clear_pixels();
                    // and so do the names of the denoised pictures of photos that remove hot pixels (#5650)
                    s.denoise_hot_pixel_limit_changed();
                    // (and the preset previews' Auto white balance worked out on those pixels)
                    s.auto_wb_memo.clear();
                }
            }
            Ok(json!({"percent": crate::files::hot_pixel_limit() * 100.0, "default": lightcraft_raw::HOT_PIXEL_MAX_SHARE * 100.0}))
        }),
        cmd!(read "journal.list", "Command Journal", [], None, "{limit?}", always, |s, p| {
            let lim = p.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
            let start = s.journal.len().saturating_sub(lim);
            Ok(Value::Array(s.journal[start..].iter().map(|(c, p)| json!({"command": c, "params": p})).collect()))
        }),
    ]
}

#[cfg(test)]
mod pagination_tests {
    use super::*;

    #[test]
    fn offsets_and_limits_saturate_instead_of_wrapping_on_wasm() {
        assert_eq!(pagination_usize(0), 0);
        assert_eq!(pagination_usize(200), 200);
        assert_eq!(pagination_usize(u64::MAX), usize::MAX);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(pagination_usize(u64::from(u32::MAX) + 1), usize::MAX);
    }

    #[test]
    fn catalog_query_with_album_filter_uses_library_sort_when_sort_is_omitted() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};

        let mut s = Session::new();
        for (id, name, date) in [(1, "c.jpg", "2026-01-03T10:00:00"), (2, "a.jpg", "2026-01-01T10:00:00"), (3, "b.jpg", "2026-01-02T10:00:00")] {
            let photo = Photo::new(PhotoId(id), Source::Demo { scene: id as u32 }, name, "JPEG", 100, 100, date);
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let album = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
        s.execute("album.addPhotos", &json!({"id": album, "ids": [1, 2, 3]})).unwrap();

        s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();

        let names =
            |res: Value| -> Vec<String> { res["photos"].as_array().unwrap().iter().map(|p| p["fileName"].as_str().unwrap().to_string()).collect() };

        let by_session_sort = s.execute("catalog.query", &json!({"filter": {"album": album}})).unwrap();
        assert_eq!(names(by_session_sort), vec!["a.jpg", "b.jpg", "c.jpg"]);

        let by_explicit_sort =
            s.execute("catalog.query", &json!({"filter": {"album": album}, "sort": {"key": "fileName", "ascending": false}})).unwrap();
        assert_eq!(names(by_explicit_sort), vec!["c.jpg", "b.jpg", "a.jpg"]);
    }
}

#[cfg(test)]
mod memory_budget_tests {
    use serde_json::json;

    use crate::{EngineError, Session};

    /// Issue #3706: an `mb` that is there but isn't a number is refused, not taken as "report only".
    #[test]
    fn a_memory_budget_that_is_not_a_number_is_refused() {
        let mut s = Session::new();
        let before = crate::memory::budget();
        for mb in [json!("512"), json!(true), json!([512]), json!({"mb": 512})] {
            let r = s.execute("app.memoryBudget", &json!({ "mb": mb }));
            assert!(
                matches!(&r, Err(EngineError::BadParams { cmd, msg }) if cmd == "app.memoryBudget" && msg.contains("64") && msg.contains("1048576")),
                "{mb}: {r:?}"
            );
        }
        assert_eq!(crate::memory::budget(), before, "a refused call changes nothing");
    }

    /// Missing or null `mb`: the report only; numbers out of 64..1048576, other than 0, are refused.
    #[test]
    fn a_missing_null_or_out_of_range_memory_budget_changes_nothing() {
        let mut s = Session::new();
        let before = crate::memory::budget();
        for p in [json!({}), json!({"mb": null})] {
            let r = s.execute("app.memoryBudget", &p).unwrap();
            assert_eq!(r["budget"].as_u64(), Some(before as u64), "{p}: {r}");
        }
        for mb in [json!(0.5), json!(63), json!(1_048_577), json!(-1)] {
            let r = s.execute("app.memoryBudget", &json!({ "mb": mb }));
            assert!(matches!(&r, Err(EngineError::BadParams { cmd, .. }) if cmd == "app.memoryBudget"), "{mb}: {r:?}");
        }
        assert_eq!(crate::memory::budget(), before, "nothing changed");
    }

    /// A number in range is applied: the process-wide budget and this session's cache share; then
    /// 0 goes back to the automatic budget. Run in a process of its own, so the other tests in this
    /// one keep their budget.
    #[test]
    fn a_memory_budget_in_range_is_applied_and_0_goes_back_to_the_automatic_one() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cmd::query::memory_budget_tests::applies_a_memory_budget_in_its_own_process", "--ignored", "--test-threads=1"])
            .env("LC_MEMORY_BUDGET_CHILD", "1")
            // the automatic budget must differ from the ones the child sets, which an override
            // such as LIGHTCRAFT_MEMORY_MB=1048576 would not
            .env_remove("LIGHTCRAFT_MEMORY_MB")
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }

    /// The child of [`a_memory_budget_in_range_is_applied_and_0_goes_back_to_the_automatic_one`].
    #[test]
    #[ignore = "run by a_memory_budget_in_range_is_applied_and_0_goes_back_to_the_automatic_one in a process of its own"]
    fn applies_a_memory_budget_in_its_own_process() {
        if std::env::var_os("LC_MEMORY_BUDGET_CHILD").is_none() {
            return;
        }
        let mut s = Session::new();
        // a budget other than the one the process has, in whole MB (and a fractional one), and both
        // ends of the range, which are accepted: setting a budget only moves limits (nothing is
        // allocated, even for 1 TiB), and this process runs nothing else
        let mb = if crate::memory::budget() == 512 << 20 { 768.0 } else { 512.0 };
        for mb in [mb, mb + 0.5, 64.0, 1_048_576.0] {
            let r = s.execute("app.memoryBudget", &json!({ "mb": mb })).unwrap();
            let bytes = (mb * 1_048_576.0) as u64;
            assert_eq!(r["budget"].as_u64(), Some(bytes), "{r}");
            assert_eq!(r["cacheBudget"].as_u64(), Some(bytes / 2), "{r}");
            assert_eq!(crate::memory::budget() as u64, bytes);
        }
        // 0, the one number below 64 that is accepted, leaves the explicit budget just set for the
        // automatic one (#3072), as a fresh process computes it
        let automatic = crate::memory::default_budget();
        assert_ne!(crate::memory::budget(), automatic, "the budget set above is not the automatic one");
        let r = s.execute("app.memoryBudget", &json!({ "mb": 0 })).unwrap();
        assert_eq!(r["budget"].as_u64(), Some(automatic as u64), "{r}");
        assert_eq!(r["cacheBudget"].as_u64(), Some(crate::memory::cache_share(automatic) as u64), "{r}");
        assert_eq!(crate::memory::budget(), automatic);
    }
}
