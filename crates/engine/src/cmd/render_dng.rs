//! Render to DNG on the selected photos (`photo.renderDng`): each photo is rendered with its edit
//! as a linear DNG (the `rendereddng` export format: 16-bit float, the edit baked in, HDR edits
//! keeping their highlights) next to its original as `<name>-Rendered.dng` (never replacing a
//! file), added to the library and stacked on top of its original, expanded so both show.
//!
//! Split like Reload from Disk so the app can render on a worker thread: [`plan`] sets the renders
//! up from the session, [`Plan::render`] does the heavy part without it (cancellable, with
//! progress), and [`apply`] adds what was written to the library. The command itself (agents, CLI,
//! MCP) does all three at once.

use std::sync::atomic::{AtomicBool, Ordering};

use lightcraft_catalog::{MediaKind, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_selection};
use crate::export::{Conflict, Destination, DestinationMode, ExportFormat, ExportOptions, OutputSpace, PreparedExport};
use crate::{Result, Session};

const C: &str = "photo.renderDng";

/// What a rendered DNG's file name adds to its original's.
pub const SUFFIX: &str = "-Rendered";

/// The export a Render to DNG makes: full size, no output sharpening or watermark, in Rec. 2020
/// (a linear float file holds any colour of the edit; sRGB would clip saturated ones), next to the
/// original under a free name.
pub fn options() -> ExportOptions {
    ExportOptions {
        format: ExportFormat::RenderedDng,
        naming: format!("{{name}}{SUFFIX}"),
        conflict: Conflict::Unique,
        destination_mode: DestinationMode::SameAsOriginal,
        color_space: OutputSpace::Rec2020,
        // photos edited in HDR keep their highlights above white; the others render as SDR
        hdr: true,
        ..Default::default()
    }
}

/// The renders of one Render to DNG, set up from the session ([`plan`]). `Send`: it can be
/// rendered on another thread.
pub struct Plan {
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    /// The photo each of `items` renders, in order.
    photos: Vec<PhotoId>,
    /// The file name of each of `photos`, for a failure reported without a render.
    names: Vec<String>,
    /// Photos refused before anything was rendered: `{photo, file, error}`.
    refused: Vec<Value>,
}

impl Plan {
    /// How many photos will be rendered.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// How many photos were asked for: those that will be rendered and those refused.
    pub fn asked(&self) -> usize {
        self.items.len() + self.refused.len()
    }

    /// Render each photo and hand its DNG to `write` (path, bytes). Doesn't touch the session.
    /// `progress(done, next file)` is called before each photo; once `cancel` is set no further
    /// photo is started. A photo that fails is reported and the others still render.
    pub fn render(
        self,
        write: &mut dyn FnMut(&str, &[u8]) -> std::result::Result<(), String>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize, &str),
    ) -> Rendered {
        let Plan { items, opts, photos, names, refused } = self;
        let exists = |path: &str| std::path::Path::new(path).exists();
        let files = crate::export::run_batch(items, &opts, &Destination::default(), write, &exists, false, &mut |done, name| {
            progress(done, name);
            !cancel.load(Ordering::Relaxed)
        });
        let files = files.unwrap_or_else(|e| photos.iter().zip(&names).map(|(id, file)| json!({"photo": id.0, "file": file, "error": e})).collect());
        Rendered { cancelled: cancel.load(Ordering::Relaxed) && files.len() < photos.len(), photos, refused, files }
    }
}

/// What [`Plan::render`] wrote, for [`apply`].
pub struct Rendered {
    photos: Vec<PhotoId>,
    refused: Vec<Value>,
    /// One per photo rendered (or failed) before a cancel, in the order of `photos`: as
    /// [`crate::export::run_batch`] reports them.
    files: Vec<Value>,
    pub cancelled: bool,
}

impl Rendered {
    /// How many DNGs were written.
    pub fn written(&self) -> usize {
        self.files.iter().filter(|f| f.get("path").is_some()).count()
    }
}

/// The photos `p` targets (`ids`, else the selection) set up for rendering. A demo photo (no folder
/// of its own), a video or a photo that isn't in the library is refused here and reported by
/// [`apply`]. No file-system calls.
pub fn plan(s: &mut Session, p: &Value) -> Result<Plan> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| seen.insert(*id)).collect();
    if ids.is_empty() {
        return Err(bad(C, "no photos selected"));
    }
    let (mut photos, mut names, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    for id in ids {
        let Some(ph) = s.catalog.photo(id) else {
            refused.push(json!({"photo": id.0, "file": Value::Null, "error": "the photo is not in the library"}));
            continue;
        };
        let why = match (&ph.source, ph.kind) {
            (Source::Demo { .. }, _) => Some("a generated demo photo has no folder to write its DNG next to"),
            (_, MediaKind::Video) => Some("a video can't be rendered to DNG"),
            _ => None,
        };
        match why {
            Some(why) => refused.push(json!({"photo": id.0, "file": ph.file_name, "error": why})),
            None => {
                photos.push(id);
                names.push(ph.file_name.clone());
            }
        }
    }
    let opts = options();
    let items = crate::export::prepare_batch(s, &photos, &opts).map_err(|e| bad(C, e))?;
    Ok(Plan { items, opts, photos, names, refused })
}

/// Add what [`Plan::render`] wrote to the library: each DNG is imported, stacked on top of its
/// original (expanded) and selected. → `{rendered: [{id, path, original}], failed: [{photo, file,
/// error}], cancelled}`. A DNG identical to a photo already in the library (the same edit rendered
/// again) isn't kept twice: the new file is removed and the photo already there is reported.
pub fn apply(s: &mut Session, r: Rendered) -> Result<Value> {
    let Rendered { photos, refused, files, cancelled } = r;
    let mut failed = refused;
    let mut rendered = Vec::new();
    for (orig, file) in photos.iter().zip(&files) {
        let Some(path) = file.get("path").and_then(Value::as_str) else {
            failed.push(file.clone());
            continue;
        };
        match add(s, *orig, path) {
            Ok(v) => rendered.push(v),
            Err(e) => failed.push(json!({"photo": orig.0, "file": path, "error": e})),
        }
    }
    let new: Vec<PhotoId> = rendered.iter().filter_map(|v| v["id"].as_u64()).map(PhotoId).collect();
    if !new.is_empty() {
        s.selection = crate::Selection { active: new.first().copied(), ids: new };
    }
    Ok(json!({"rendered": rendered, "failed": failed, "cancelled": cancelled}))
}

/// Import the DNG at `path` rendered from `orig` and stack it on top of it.
fn add(s: &mut Session, orig: PhotoId, path: &str) -> std::result::Result<Value, String> {
    let report = crate::import::import(s, &[path.to_string()], crate::import::ImportMode::Add).map_err(|e| e.to_string())?;
    let mut warnings = Vec::new();
    let (id, path, reused) = if let Some(id) = report.imported.first() {
        (*id, path.to_string(), false)
    } else if let Some((existing, "path")) = report.duplicates.first().and_then(|d| Some((d.existing?, d.reason))) {
        // this very file is in the library already (an auto-import took it while it rendered): that photo is this
        // render, so it is kept and stacked like a new one
        (existing, path.to_string(), false)
    } else if let Some(existing) = report.duplicates.first().and_then(|d| d.existing) {
        // the same bytes in another file: this one was written moments ago by this render, so it is ours to remove;
        // one that stays is said
        if let Err(e) = std::fs::remove_file(path) {
            warnings.push(format!("{path} is the same render as the photo already in the library and could not be removed: {e}"));
        }
        let at = match s.catalog.photo(PhotoId(existing)).map(|p| &p.source) {
            Some(Source::File { path }) => path.clone(),
            _ => String::new(),
        };
        (existing, at, true)
    } else {
        let why = report.failed.first().map(|(_, e)| e.clone()).unwrap_or_else(|| "it could not be added to the library".into());
        return Err(format!("the DNG was written but not added to the library: {why}"));
    };
    // a photo already in the library that is stacked stays where it is (on its original, or in a
    // stack someone put it in, which is said); an unstacked one is stacked like a new render
    let stack = if reused { s.catalog.stack_of(PhotoId(id)).map(|st| st.photos.contains(&orig)) } else { None };
    match stack {
        Some(true) => {}
        Some(false) => warnings.push(format!("{path} is the same render as a photo already in another stack, so it was left there")),
        // as Group into Stack does, without its command's selection check: the app finishes a
        // render whatever is selected by then, and `ids` may name photos that aren't selected
        None => match s.catalog.group_ops(PhotoId(id), &[PhotoId(id), orig], false) {
            Some(op) => s.commit("Group into Stack", op).map_err(|e| e.to_string())?,
            None => warnings.push(format!("{path} was added to the library but not stacked: its original is no longer in the library")),
        },
    }
    let mut v = json!({"id": id, "path": path, "original": orig.0, "reused": reused});
    if !warnings.is_empty() {
        v["warning"] = json!(warnings.join("; "));
    }
    Ok(v)
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p)?;
    let mut write = |path: &str, bytes: &[u8]| crate::export::write_file_durable(path, bytes);
    let rendered = plan.render(&mut write, &AtomicBool::new(false), &mut |_, _| {});
    apply(s, rendered)
}

pub fn specs() -> Vec<CommandSpec> {
    // `ids` names the photos itself: an empty selection doesn't hold the call back
    vec![CommandSpec {
        explicit_targets: true,
        ..cmd!(
            "photo.renderDng",
            "Render to DNG",
            ["Photo"],
            None,
            "{ids?, wait?} — render each photo with its edit as a linear DNG (16-bit float, the edit baked in) next to its original as <name>-Rendered.dng, add it to the library and stack it on top of the original; the app renders in the background unless wait is true → {rendered: [{id, path, original, reused, warning?}], failed: [{photo, file, error}] (file is null for a photo not in the library), cancelled}",
            has_selection,
            run
        )
    }]
}
