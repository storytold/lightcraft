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

use lightcraft_catalog::{MediaKind, Op, PhotoId, Source};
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
    /// The names the library's photos already have.
    held: HeldPaths,
}

/// The paths the library's DNGs are recorded at, also those whose file isn't there any more (moved outside the app, or
/// on a disk that is away). A new DNG at one of them would be taken for the photo already recorded there, so it never
/// gets such a name.
pub struct HeldPaths(std::collections::HashSet<String>);

impl HeldPaths {
    fn of(catalog: &lightcraft_catalog::Catalog) -> Self {
        let dngs = catalog.photos().filter_map(|p| match &p.source {
            Source::File { path } => Some(Self::key(path)).filter(|k| k.ends_with(".dng")),
            _ => None,
        });
        Self(dngs.collect())
    }

    /// Letter case and the kind of slash don't tell two names apart: on many disks they are one file.
    fn key(path: &str) -> String {
        path.replace('\\', "/").to_lowercase()
    }

    pub fn contains(&self, path: &str) -> bool {
        self.0.contains(&Self::key(path))
    }

    /// Whether a new DNG may not be called `path` although no file is there: a photo is recorded at it, or an XMP
    /// sidecar for that name is (a photo's that was deleted or moved), whose edits the import would give to the new DNG.
    fn reserves(&self, path: &str) -> bool {
        self.contains(path) || crate::sidecar::find_sidecar(path, crate::sidecar::SidecarNaming::default()).is_some()
    }
}

/// Writes one DNG: `(path picked, bytes, names it must not take)` → the path it was written to ([`write_new`]).
pub type WriteDng<'a> = dyn FnMut(&str, &[u8], &HeldPaths) -> std::result::Result<String, String> + 'a;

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

    /// Render each photo and hand its DNG to `write`, which answers with the path it wrote
    /// ([`write_new`]). Doesn't touch the session.
    /// `progress(done, next file)` is called before each photo; once `cancel` is set no further
    /// photo is started. A photo that fails is reported and the others still render.
    pub fn render(self, write: &mut WriteDng<'_>, cancel: &AtomicBool, progress: &mut dyn FnMut(usize, &str)) -> Rendered {
        let Plan { items, opts, photos, names, refused, held } = self;
        let exists = |path: &str| std::path::Path::new(path).exists() || held.reserves(path);
        // the DNGs written under another name than the free one the batch picked: that was taken since
        let mut renamed = std::collections::HashMap::new();
        let mut place = |path: &str, bytes: &[u8]| {
            let at = write(path, bytes, &held)?;
            if at != path {
                renamed.insert(path.to_string(), at);
            }
            Ok(())
        };
        let files = crate::export::run_batch(items, &opts, &Destination::default(), &mut place, &exists, false, &mut |done, name| {
            progress(done, name);
            !cancel.load(Ordering::Relaxed)
        });
        let mut files =
            files.unwrap_or_else(|e| photos.iter().zip(&names).map(|(id, file)| json!({"photo": id.0, "file": file, "error": e})).collect());
        for file in &mut files {
            if let Some(at) = file["path"].as_str().and_then(|p| renamed.remove(p)) {
                file["path"] = json!(at);
            }
        }
        Rendered { cancelled: cancel.load(Ordering::Relaxed) && files.len() < photos.len(), photos, refused, files }
    }
}

/// Write a rendered DNG as the new file `path`, synced to disk, and return the path it got. A file is
/// never replaced: when the name was taken after it was picked (by another render, or by anything
/// else), the DNG gets the next free one (`a-Rendered.dng`, `a-Rendered-2.dng`, …) that `held` doesn't reserve.
pub fn write_new(path: &str, bytes: &[u8], held: &HeldPaths) -> std::result::Result<String, String> {
    let p = std::path::Path::new(path);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    // a name that has a number already goes on from it
    let numbered = stem.rsplit_once('-').filter(|(base, _)| base.ends_with(SUFFIX)).and_then(|(base, n)| Some((base, n.parse::<u32>().ok()?)));
    let (base, n) = numbered.unwrap_or((&stem, 1));
    let later = (n.saturating_add(1)..).map(|n| p.with_file_name(format!("{base}-{n}.dng")));
    let mut free = std::iter::once(p.to_path_buf()).chain(later).filter(|p| !held.reserves(&p.to_string_lossy()));
    let at = lightcraft_catalog::safe_file::write_new_unique(&mut free, bytes);
    at.map(|at| at.to_string_lossy().into_owned()).map_err(|e| format!("{path}: {e}"))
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
/// of its own), a video, a photo that isn't in the library or one whose render can't be set up (its AI
/// Defringe model isn't installed) is refused here and reported by [`apply`]; the others still render. No
/// file-system calls.
pub fn plan(s: &mut Session, p: &Value) -> Result<Plan> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| seen.insert(*id)).collect();
    if ids.is_empty() {
        return Err(bad(C, "no photos selected"));
    }
    let (mut wanted, mut refused) = (Vec::new(), Vec::new());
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
            None => wanted.push((id, ph.file_name.clone())),
        }
    }
    let opts = options();
    let held = HeldPaths::of(&s.catalog);
    let ids: Vec<PhotoId> = wanted.iter().map(|(id, _)| *id).collect();
    let (mut items, mut photos, mut names) = (Vec::new(), Vec::new(), Vec::new());
    for ((id, name), item) in wanted.into_iter().zip(crate::export::prepare_each(s, &ids, &opts)) {
        match item {
            Ok(item) => {
                items.push(item);
                photos.push(id);
                names.push(name);
            }
            Err(e) => refused.push(json!({"photo": id.0, "file": name, "error": e})),
        }
    }
    Ok(Plan { items, opts, photos, names, refused, held })
}

/// Add what [`Plan::render`] wrote to the library: each DNG is imported, stacked on top of its
/// original (expanded) and selected. → `{rendered: [{id, path, original}], failed: [{photo, file,
/// error}], cancelled}`. A DNG identical to a photo already in the library (the same edit rendered
/// again) isn't kept twice: the new file is removed and the photo already there is reported (brought
/// back when it was in Recently Deleted; if its own file is gone, the new one is kept as its file). The new
/// file is removed only when that photo's file still holds the same bytes, else it is kept and
/// reported in `failed` with where it is.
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
    // (a photo and its virtual copy with the same edit give one DNG: a row each, selected once)
    let mut seen = std::collections::HashSet::new();
    let new: Vec<PhotoId> = rendered.iter().filter_map(|v| v["id"].as_u64()).map(PhotoId).filter(|id| seen.insert(*id)).collect();
    if !new.is_empty() {
        s.selection = crate::Selection { active: new.first().copied(), ids: new };
        // (both are indices into the photo shown before)
        s.active_mask = None;
        s.active_spot = None;
    }
    Ok(json!({"rendered": rendered, "failed": failed, "cancelled": cancelled}))
}

/// Import the DNG at `path` rendered from `orig` and stack it on top of it.
fn add(s: &mut Session, orig: PhotoId, path: &str) -> std::result::Result<Value, String> {
    let report = crate::import::import(s, &[path.to_string()], crate::import::ImportMode::Add).map_err(|e| e.to_string())?;
    let mut warnings = Vec::new();
    // the photo the library had already: skipped as a duplicate, or brought back from Recently Deleted
    let restored = report.restored.first().copied();
    let duplicate = report.duplicates.first().and_then(|d| Some((d.existing?, d.reason)));
    let (id, path, reused) = if let Some(id) = report.imported.first() {
        (*id, path.to_string(), false)
    } else if let Some((existing, "path")) = duplicate {
        // this very file is in the library already (an auto-import took it while it rendered): that photo is this
        // render, so it is kept and stacked like a new one
        (existing, path.to_string(), false)
    } else if let Some(existing) = restored.or(duplicate.map(|(id, _)| id)) {
        // the library has these bytes in another file, going by the hash it keeps: that file may have been replaced,
        // moved or taken offline since, and this one is then the only copy of the render
        let at = match s.catalog.photo(PhotoId(existing)).map(|p| &p.source) {
            Some(Source::File { path }) => path.clone(),
            _ => String::new(),
        };
        let (kept, new) = (std::path::Path::new(&at), std::path::Path::new(path));
        // a photo brought back whose own file was gone has this one now: nothing is left over
        let its_own = restored.is_some() && (kept == new || lightcraft_catalog::safe_file::same_file_strict(kept, new).unwrap_or(false));
        if !its_own {
            if !another_copy(kept, new) {
                let back = if restored.is_some() { " (that photo was brought back from Recently Deleted)" } else { "" };
                return Err(format!(
                    "the DNG was written to {path} but not added to the library: the same render was added before as {at}, and that file is missing or has changed{back}"
                ));
            }
            // this one was written moments ago by this render, so it is ours to remove; one that stays is said
            if let Err(e) = std::fs::remove_file(new) {
                warnings.push(format!("{path} is the same render as the photo already in the library and could not be removed: {e}"));
            }
        }
        (existing, at, true)
    } else {
        let why = report.failed.first().map(|(_, e)| e.clone()).unwrap_or_else(|| "it could not be added to the library".into());
        return Err(format!("the DNG was written but not added to the library: {why}"));
    };
    // a photo the library had already may be stacked: on its original it is brought to the top, where the result can be
    // seen; a stack someone put it in without its original is left as it is, and said
    match s.catalog.stack_of(PhotoId(id)).cloned() {
        Some(st) if st.photos.contains(&orig) => {
            if st.top() != PhotoId(id) || st.collapsed {
                let mut photos = vec![PhotoId(id)];
                photos.extend(st.photos.iter().copied().filter(|p| *p != PhotoId(id)));
                s.commit("Set as Top of Stack", Op::SetStack { id: st.id, photos, collapsed: false }).map_err(|e| e.to_string())?;
            }
        }
        Some(_) => warnings.push(format!("{path} is already in another stack, so it was left there")),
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

/// Is `kept` a file of its own, not `new` under another name, that holds the same bytes as `new`? False
/// also when either can't be read.
fn another_copy(kept: &std::path::Path, new: &std::path::Path) -> bool {
    use std::io::{BufRead, BufReader};
    let same = || -> std::io::Result<bool> {
        if lightcraft_catalog::safe_file::same_file_strict(kept, new)? {
            return Ok(false);
        }
        let (a, b) = (std::fs::File::open(kept)?, std::fs::File::open(new)?);
        if a.metadata()?.len() != b.metadata()?.len() {
            return Ok(false);
        }
        let (mut a, mut b) = (BufReader::with_capacity(1 << 20, a), BufReader::with_capacity(1 << 20, b));
        loop {
            let (x, y) = (a.fill_buf()?, b.fill_buf()?);
            let n = x.len().min(y.len());
            if n == 0 {
                return Ok(x.len() == y.len());
            }
            if x.get(..n) != y.get(..n) {
                return Ok(false);
            }
            a.consume(n);
            b.consume(n);
        }
    };
    same().unwrap_or(false)
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p)?;
    let rendered = plan.render(&mut write_new, &AtomicBool::new(false), &mut |_, _| {});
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
