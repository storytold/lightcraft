//! Move Files to Trash…: the questions before `photo.trashFiles` (see `lightcraft_engine::trash`).
//! Taking a photo out of the library never touches its file, except here, and here it is always
//! asked first: once for the Trash, and once more before a file on a disk without a Trash is
//! erased for good. The move to the Trash runs in the background ([`crate::trash_run`]).

use std::collections::HashSet;
use std::sync::Arc;

use lightcraft_catalog::{Photo, PhotoId, Source, query::in_folder};
use lightcraft_engine::{KeptRaw, LibrarySource};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::i18n::tr;
use crate::state::Dialog;
use crate::trash_run::{EraseAsk, OriginalCheck};

pub(crate) const CHECKING: &str = "Checking original files…";
const CHECK_FAILED: &str = "Could not check the original files";
pub(crate) const MENU_LABEL: &str = "Move Files to Trash…";

/// What is being asked.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TrashAsk {
    /// Move these photos' files to the Trash? (`emptying`: they are all of Recently Deleted.)
    /// `since`: when it took another question's place (the Delete question's second answer):
    /// its button waits a moment then, as the Erase question's always does. `library`: the
    /// library it was asked in (`Session::library_generation`): ids are numbered per library, so
    /// in another one they name other photos, whose files must not go.
    Trash {
        ids: Vec<u64>,
        emptying: bool,
        since: Option<f64>,
        library: u64,
        #[serde(skip)]
        local_folder: bool,
        /// The answer to Delete JPEGs, Keep Raws, with the pairs that question was about: a JPEG goes only while its
        /// raw is that one, unchanged, when it does.
        #[serde(skip)]
        keep_raws: Option<Vec<KeptRaw>>,
        /// The catalog sources reviewed in this question, in id order.
        #[serde(skip)]
        sources: Vec<Source>,
        #[serde(skip)]
        check: OriginalCheck,
    },
    /// These photos are on a disk without a Trash: erase their files for good? `since`: when it
    /// came up (its button waits a moment, so a second click meant for the question before it
    /// does not answer this one). `library`: as for `Trash`.
    Erase {
        ids: Vec<u64>,
        since: f64,
        library: u64,
        #[serde(skip)]
        local_folder: bool,
        /// The `retryOf` of the report that listed them: what was looked at then is what may be
        /// erased.
        #[serde(skip)]
        report: String,
    },
}

/// How long the Erase question's button stays unavailable after it came up (s).
pub const ERASE_SETTLE_SECONDS: f64 = 1.0;

pub(crate) fn checking(app: &LightcraftApp) -> bool {
    matches!(&app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { check, .. })) if check.result().is_none())
}

/// Whether the question's button can be pressed yet.
pub(crate) fn armed(app: &LightcraftApp, ask: &TrashAsk) -> bool {
    if let TrashAsk::Trash { check, .. } = ask
        && !matches!(check.result(), Some(Ok(_)))
    {
        return false;
    }
    settling(app, ask) <= 0.0
}

/// How long the question's button still waits after the question came up (s).
fn settling(app: &LightcraftApp, ask: &TrashAsk) -> f64 {
    match ask {
        TrashAsk::Trash { since: None, .. } => 0.0,
        TrashAsk::Trash { since: Some(since), .. } | TrashAsk::Erase { since, .. } => since + ERASE_SETTLE_SECONDS - app.tick_now(),
    }
}

/// Whether this build can move files to a Trash at all (not on Windows or in the browser yet).
pub fn available() -> bool {
    lightcraft_engine::trash::available()
}

pub(crate) fn in_local_folder(app: &LightcraftApp) -> bool {
    app.session.source == LibrarySource::Folder
}

/// Whether Delete is Local's own, which moves the folder's files to the Trash. Where there is no
/// Trash to move them to, Delete in Local is the same as in the library: to Recently Deleted.
pub(crate) fn local_delete(app: &LightcraftApp) -> bool {
    available() && in_local_folder(app)
}

fn local_target(app: &LightcraftApp, photo: &Photo) -> bool {
    !photo.deleted
        && matches!(&photo.source, Source::File { path } if app.session.browse.as_ref().is_some_and(|b| in_folder(path, &b.path, b.subfolders)))
}

pub(crate) fn local_delete_enabled(app: &LightcraftApp) -> bool {
    available()
        && app.trash_run.is_none()
        && !app.session.trash_busy()
        && app.session.selected().iter().filter_map(|id| app.session.catalog.photo(*id)).any(|photo| local_target(app, photo))
}

/// Said by a Local question about photos that are in My Photos as well as in the folder.
const LEAVES_MY_PHOTOS: &str = "Photos added to My Photos are removed from it too, and do not go to Recently Deleted.";

fn any_in_my_photos(app: &LightcraftApp, ids: &[u64]) -> bool {
    ids.iter().any(|id| app.session.catalog.photo(PhotoId(*id)).is_some_and(|p| !p.local))
}

/// Open the first question, for the selected photos or (`recentlyDeleted`) for every photo in
/// Recently Deleted. Photos only browsed in Local are left out: they are not the library's.
pub fn open(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    open_with_scope(app, p, false, None)
}

/// The Delete question's second answer: the same question about the files of the photos it was about.
pub(crate) fn open_after_delete_question(app: &mut LightcraftApp, ids: &[u64], keep_raws: Option<Vec<KeptRaw>>) -> Result<Value, String> {
    open_with_scope(app, &json!({"settle": true, "ids": ids}), false, keep_raws)
}

/// Local's Delete action is about the files in the browsed folder, including Local-only records.
pub(crate) fn open_local(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    open_with_scope(app, p, true, None)
}

fn open_with_scope(app: &mut LightcraftApp, p: &Value, local_folder: bool, keep_raws: Option<Vec<KeptRaw>>) -> Result<Value, String> {
    if !available() {
        return Err(crate::i18n::tr("Moving files to the Trash is not available here yet").to_string());
    }
    // (`trash_busy`: an Undo or Redo is moving files, and the answer would be refused)
    if app.trash_run.is_some() || app.session.trash_busy() {
        return Err(crate::i18n::tr("Files are already being moved to the Trash").to_string());
    }
    // an Erase question from an earlier run is not queued anywhere else: this would replace it
    if matches!(app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. }))) {
        return Err(crate::i18n::tr("Answer the question about erasing files first").to_string());
    }
    let emptying = !local_folder && p.get("recentlyDeleted").and_then(Value::as_bool).unwrap_or(false);
    let cat = &app.session.catalog;
    let photos: Vec<_> = if emptying {
        cat.photos().filter(|p| p.deleted && !p.local).collect()
    } else {
        // (Local shows no stacks: its files are the ones picked)
        let targets = if local_folder { app.session.targets(p) } else { app.session.delete_targets(p) };
        targets
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|id| cat.photo(id))
            .filter(|p| if local_folder { local_target(app, p) } else { !p.local })
            .collect()
    };
    if photos.is_empty() {
        return Err(tr(if emptying {
            "Recently Deleted is empty"
        } else if local_folder {
            "No photos in this folder are selected"
        } else {
            "No photos of the library are selected"
        })
        .to_string());
    }
    // the command would refuse this only after the person said yes
    if let Some(why) = lightcraft_engine::trash::too_many(photos.len()) {
        return Err(why);
    }
    let (ids, sources): (Vec<_>, Vec<_>) = photos.into_iter().map(|p| (p.id.0, p.source.clone())).unzip();
    let check = OriginalCheck::start(ids.clone(), sources.clone()).map_err(|_| tr(CHECK_FAILED).to_string())?;
    // (in place of another question: a second click meant for that one must not answer this)
    let since = p.get("settle").and_then(Value::as_bool).unwrap_or(false).then(|| app.tick_now());
    let library = app.session.library_generation();
    app.ui.dialog = Some(Dialog::TrashFiles(TrashAsk::Trash { ids, emptying, since, library, local_folder, keep_raws, sources, check }));
    Ok(Value::Null)
}

pub(crate) fn title(ask: &TrashAsk) -> &'static str {
    match ask {
        TrashAsk::Trash { .. } => "Move Files to Trash",
        TrashAsk::Erase { .. } => "Erase Files",
    }
}

pub(crate) fn button(ask: &TrashAsk) -> &'static str {
    match ask {
        TrashAsk::Trash { .. } => "Move to Trash",
        TrashAsk::Erase { .. } => "Erase Files",
    }
}

/// What the question says: what goes where, and what Undo can and can't do about it.
pub(crate) fn body(app: &LightcraftApp, ui: &mut egui::Ui, ask: &TrashAsk) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let dim = |ui: &mut egui::Ui, text: &str| {
        ui.label(egui::RichText::new(crate::i18n::tr(text)).color(t.text_dim));
    };
    ui.set_max_width(460.0);
    // the button comes on by itself: nothing else may draw a frame then
    let left = settling(app, ask);
    if left > 0.0 {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
    }
    if matches!(ask, TrashAsk::Trash { check, .. } if check.result().is_none()) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    match ask {
        TrashAsk::Trash { ids, sources, check, local_folder, .. } => {
            ui.label(match ids.len() {
                1 => crate::i18n::tr("Move this photo's file to the Trash?").to_string(),
                n => crate::i18n::tr_format!("Move the files of {n} photos to the Trash?", n = n),
            });
            names(app, ui, ids, Some(sources));
            dim(
                ui,
                if *local_folder {
                    "The files move out of this folder and into the system Trash, with their XMP sidecars."
                } else {
                    "The photos leave the library, also Recently Deleted. Their files go to the system Trash, with their XMP sidecars."
                },
            );
            if *local_folder && any_in_my_photos(app, ids) {
                dim(ui, LEAVES_MY_PHOTOS);
            }
            dim(ui, "Undo brings the photos back and moves the files back, as long as they are still in the Trash.");
            let status = match check.result() {
                None => CHECKING,
                Some(Ok(_)) => "Original file check complete.",
                Some(Err(_)) => CHECK_FAILED,
            };
            let response = ui.push_id("trashOriginalStatus", |ui| ui.label(tr(status))).inner;
            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                crate::widgets::announce_live(&response);
            }
        }
        TrashAsk::Erase { ids, local_folder, .. } => {
            ui.label(match ids.len() {
                1 => crate::i18n::tr("This photo is on a disk that has no Trash. Erase its file for good?").to_string(),
                n => crate::i18n::tr_format!("{n} photos are on a disk that has no Trash. Erase their files for good?", n = n),
            });
            names(app, ui, ids, None);
            ui.label(
                egui::RichText::new(crate::i18n::tr("This cannot be undone: the files are not kept anywhere."))
                    .color(crate::theme::label_color(lightcraft_catalog::ColorLabel::Red)),
            );
            dim(ui, "Only these files are erased; XMP sidecars beside them stay.");
            if *local_folder && any_in_my_photos(app, ids) {
                dim(ui, LEAVES_MY_PHOTOS);
            }
            dim(
                ui,
                if *local_folder {
                    "Cancel leaves the files in their folder."
                } else {
                    "Cancel leaves these photos in the library and their files where they are."
                },
            );
        }
    }
}

/// The first few of the files a question is about, then how many more.
fn names(app: &LightcraftApp, ui: &mut egui::Ui, ids: &[u64], sources: Option<&[Source]>) {
    const SHOWN: usize = 5;
    let t = crate::theme::Tokens::get(ui.ctx());
    for (index, id) in ids.iter().take(SHOWN).enumerate() {
        let photo = app.session.catalog.photo(PhotoId(*id));
        let source = sources.and_then(|sources| sources.get(index)).or_else(|| photo.map(|p| &p.source));
        let text = match source {
            Some(Source::File { path }) => path,
            Some(Source::Demo { .. }) => match photo {
                Some(p) => &p.file_name,
                None => continue,
            },
            None => continue,
        };
        ui.label(egui::RichText::new(text).color(t.text_dim));
    }
    if ids.len() > SHOWN {
        ui.label(egui::RichText::new(crate::i18n::tr_format!("…and {n} more", n = ids.len() - SHOWN)).color(t.text_dim));
    }
}

/// Do what was asked. The move to the Trash starts in the background and the question closes;
/// what went and what could not go is said in a notice when the work is done ([`report`]). An
/// approved erase runs at once with the report that was asked about.
pub(crate) fn run(app: &mut LightcraftApp, ask: &TrashAsk) -> Result<Value, String> {
    let (TrashAsk::Trash { library, .. } | TrashAsk::Erase { library, .. }) = ask;
    // another library opened meanwhile (from the menu bar, an agent): these numbers are other
    // photos there, and their files would go
    if *library != app.session.library_generation() {
        return Err(crate::i18n::tr("Another library was opened since the question came up: nothing was moved to the Trash or erased").to_string());
    }
    match ask {
        TrashAsk::Trash { ids, sources, check, local_folder, keep_raws, .. } => {
            let cat = &app.session.catalog;
            if ids.len() != sources.len()
                || !ids.iter().zip(sources).all(|(id, source)| {
                    cat.photo(PhotoId(*id)).is_some_and(|p| &p.source == source && if *local_folder { !p.deleted } else { !p.local })
                })
            {
                return Err(
                    crate::i18n::tr("The photos or their file locations changed. Review Move Files to Trash again. No files were moved.").to_string()
                );
            }
            let originals = match check.result() {
                None => return Err(tr(CHECKING).to_string()),
                Some(Err(_)) => return Err(tr(CHECK_FAILED).to_string()),
                Some(Ok(marks)) => Arc::clone(marks),
            };
            if !KeptRaw::all_in_library(&app.session, keep_raws.as_deref().unwrap_or_default()) {
                return Err(crate::i18n::tr("The files changed since you were asked: nothing was deleted. Choose Delete again").to_string());
            }
            crate::trash_run::start(app, ids, Arc::unwrap_or_clone(originals), *local_folder, keep_raws.clone())?;
        }
        TrashAsk::Erase { ids, report: asked, library, local_folder, .. } => {
            app.tasks.report_erase = true;
            let r = if *local_folder {
                let ids: Vec<_> = ids.iter().copied().map(PhotoId).collect();
                app.session.erase_after_local_trash(&ids, asked).map_err(|e| e.to_string())
            } else {
                app.run("photo.trashFiles", json!({"ids": ids, "noTrash": "delete", "retryOf": asked}))
            };
            app.tasks.report_erase = false;
            report(app, &r?, *library, *local_folder);
        }
    }
    Ok(Value::Null)
}

/// What left: files, and photos of the library. In Local `photos` counts only those that were
/// in My Photos.
fn removal_summary(trashed: u64, erased: u64, photos: u64, local_folder: bool) -> Vec<String> {
    let mut said = Vec::new();
    if local_folder {
        if trashed > 0 {
            said.push(crate::i18n::tr_format!("Files moved to the Trash: {files}", files = trashed));
        }
        if erased > 0 {
            said.push(crate::i18n::tr_format!("Files erased: {files}", files = erased));
        }
        if photos > 0 {
            said.push(crate::i18n::tr_format!("Photos removed from My Photos: {photos}", photos = photos));
        }
    } else if photos > 0 || erased > 0 || trashed > 0 {
        said.push(if trashed > 0 && erased > 0 {
            crate::i18n::tr_format!(
                "Files moved to the Trash: {trashed}, files erased: {erased} (photos out of the library: {photos})",
                trashed = trashed,
                erased = erased,
                photos = photos
            )
        } else if erased > 0 {
            crate::i18n::tr_format!("Files erased: {files} (photos out of the library: {photos})", files = erased, photos = photos)
        } else if trashed > 0 {
            crate::i18n::tr_format!("Files moved to the Trash: {files} (photos out of the library: {photos})", files = trashed, photos = photos)
        } else {
            crate::i18n::tr_format!("Photos out of the library: {photos}", photos = photos)
        });
    }
    said
}

/// Say what a run or an approved erase did (`photo.trashFiles`'s answer `r`), and queue the Erase
/// question for the photos whose files are still on a disk without a Trash (it comes up once
/// nothing else is in the way, see [`crate::trash_run::ask_erase_later`]).
pub(crate) fn report(app: &mut LightcraftApp, r: &Value, library: u64, local_folder: bool) {
    let n = |key: &str| r[key].as_u64().unwrap_or(0);
    let list = |key: &str| r[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut seen = HashSet::new();
    let ids: Vec<u64> = list("noTrash").iter().filter_map(Value::as_u64).filter(|id| seen.insert(*id)).collect();
    let photos = n(if local_folder { "removedFromMyPhotos" } else { "removed" });
    let mut said = removal_summary(n("trashed"), n("erased"), photos, local_folder);
    let failed = list("failed");
    if let Some(first) = failed.first() {
        let n = failed.len();
        let why = first["why"].as_str().unwrap_or_default();
        said.push(if local_folder {
            crate::i18n::tr_format!("Files that could not be moved ({n}): {why}", n = n, why = why)
        } else {
            crate::i18n::tr_format!("Photos that could not be moved stay in the library ({n}): {why}", n = n, why = why)
        });
    }
    let changed_originals = list("changedOriginals");
    let changed = changed_originals.len();
    if changed > 0 {
        said.push(crate::i18n::tr_format!("Files changed since the question, not erased: {n}", n = changed));
    }
    if local_folder && changed_originals.iter().filter_map(Value::as_u64).any(|id| !seen.contains(&id)) {
        said.push(tr("To review a changed file, open its folder in Local and use Delete again.").to_string());
    }
    let stopped = n("stopped");
    if stopped > 0 {
        said.push(if local_folder {
            crate::i18n::tr_format!("Stopped: files left in the folder: {n}", n = stopped)
        } else {
            crate::i18n::tr_format!("Stopped: photos not reached stay in the library: {n}", n = stopped)
        });
    }
    // what left the library without a file being moved, and sidecars that were left
    if n("missing") > 0 {
        said.push(crate::i18n::tr_format!("Photos whose file was already gone: {n}", n = n("missing")));
    }
    if n("shared") > 0 {
        said.push(crate::i18n::tr_format!("Files other photos still use, kept: {n}", n = n("shared")));
    }
    if n("sidecarsLeft") > 0 {
        said.push(crate::i18n::tr_format!("Sidecars left in place: {n}", n = n("sidecarsLeft")));
    }
    let save_error = r["notSaved"].as_str();
    if save_error.is_some() {
        app.ui.unsaved_seen = app.session.unsaved().is_some();
    }
    let plain =
        save_error.is_none() && failed.is_empty() && changed == 0 && ["stopped", "missing", "sidecarsLeft", "shared"].iter().all(|key| n(key) == 0);
    said.extend(save_error.map(str::to_string));
    if !said.is_empty() {
        crate::trash_run::say(app, said.join(" · "), if plain { 4.0 } else { 12.0 });
    }
    if let Some(report) = r["retryOf"].as_str()
        && !ids.is_empty()
    {
        app.trash_erase_later.push_back(EraseAsk { ids, report: report.to_string(), library, local_folder });
    }
}
