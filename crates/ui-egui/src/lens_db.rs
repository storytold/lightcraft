//! The lens database on request: the first launch offers lensfun's database once (its size, Download / Not Now,
//! [`offer`]), Settings ▸ General can download it any time ([`download_default`]), and nothing is fetched without
//! that click (`lightcraft_engine::lensfun_download::fetch_on_start` decides; an activity row while it runs).
//! Whenever the database in use changes
//! (it arrived, a newer pin replaced it) or Enable Lens Corrections is ticked on a photo without a profile, the
//! library's raws that have none are looked up again on a worker thread (`lightcraft_engine::cmd::lens_refresh`);
//! when its files were replaced, so are those whose profile came from the database and those that named no lens.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use lightcraft_catalog::PhotoId;
use lightcraft_develop::LensSource;
use lightcraft_engine::activity::{Cancel, TaskGuard};
use lightcraft_engine::cmd::{lens_refresh, recheck};
use lightcraft_engine::media::FileProbe;
use lightcraft_engine::{lens_profiles, lensfun_download};
use web_time::{Duration, Instant};

use crate::LightcraftApp;

/// The activity stack's label while files are read for their lens.
pub const LABEL: &str = "Looking up lens profiles";
// Allow one delayed retry of a batch that could not start.
const START_RETRY_DELAY: Duration = Duration::from_secs(1);

pub(crate) struct Lookup {
    key: LookupKey,
    explicit: Option<ExplicitLookup>,
    plan: lens_refresh::Plan,
    probe: FileProbe,
    guard: TaskGuard,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    total: u64,
    found: usize,
    failed: bool,
    read_failed: bool,
    retry_at: Option<Instant>,
}

enum ExplicitLookup {
    Missing { ids: Vec<PhotoId>, committed_local: HashSet<PhotoId> },
    ReplaceLocal(Vec<PhotoId>),
}

/// Called every frame.
pub fn tick(app: &mut LightcraftApp) {
    start_download(app);
    refresh(app);
}

/// Once per run, what the start policy says ([`lensfun_download::fetch_on_start`]): offer the database, fetch it
/// (the user said yes before), or nothing. The offer waits for the window to be free (another dialog, the library
/// chooser).
fn start_download(app: &mut LightcraftApp) {
    if app.ui.lens_download_checked {
        return;
    }
    if !app.session.lens_auto_download {
        app.ui.lens_download_checked = true;
        return;
    }
    if app.ui.dialog.is_some() || crate::panels::library_problem::blocks_dialog_input(app) {
        return;
    }
    app.ui.lens_download_checked = true;
    let start = lensfun_download::fetch_on_start(app.session.lens_auto_download, app.ui.settings.lens_database);
    begin(app, start, lensfun_download::mirrors());
}

/// Act on the start policy's answer, fetching from `mirrors`. The offer counts as answered once it is shown: closing
/// it any way but Download (Not Now, Esc) is "not now", and the next start doesn't ask again.
pub(crate) fn begin(app: &mut LightcraftApp, start: lensfun_download::Start, mirrors: Vec<String>) {
    match start {
        lensfun_download::Start::Nothing => {}
        lensfun_download::Start::Ask(dir) => {
            app.ui.settings.lens_database = lensfun_download::Offer::Declined;
            app.ui.dialog = Some(crate::state::Dialog::LensDatabase { dir: dir.to_string_lossy().into_owned(), mirrors });
        }
        lensfun_download::Start::Fetch(dir) => {
            match download(app, &dir, mirrors) {
                // nothing was clicked this run: the row does not keep the Mac awake
                Ok(()) => app.session.lensfun.set_automatic(),
                Err(e) => log::warn!("lens database: {e}"),
            }
        }
    }
}

/// Download the database into `dir` from `mirrors` (the offer's Download, Settings' button): remembered as the
/// user's yes, shown in the activity stack, and read once it is in place.
pub(crate) fn download(app: &mut LightcraftApp, dir: &std::path::Path, mirrors: Vec<String>) -> Result<(), String> {
    lens_refresh::start_download(&mut app.session, dir, mirrors, lensfun_download::FILES)?;
    // a yes only once it started: a download that couldn't start isn't fetched again at the next start
    app.ui.settings.lens_database = lensfun_download::Offer::Accepted;
    Ok(())
}

/// Settings' Download Lens Database: into the app's own folder, from the usual mirrors.
pub fn download_default(app: &mut LightcraftApp) -> Result<(), String> {
    let dir = lensfun_download::default_dir().ok_or("this computer has no folder for LightCraft's data")?;
    download(app, &dir, lensfun_download::mirrors())
}

/// The offer's window: what the database does, its size, and that Settings has it later.
pub fn offer(ui: &mut egui::Ui) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.label(egui::RichText::new(crate::i18n::tr("Download lens profiles?")).strong());
    ui.add_space(gap.row);
    ui.add(
        egui::Label::new(crate::i18n::tr_format!(
            "LightCraft can correct distortion and vignetting for many lenses using the open lens database (lensfun, about {size} MB).",
            size = lensfun_download::download_megabytes()
        ))
        .wrap(),
    );
    ui.add_space(gap.row);
    ui.add(
        egui::Label::new(
            egui::RichText::new(crate::i18n::tr("Nothing is downloaded until you choose Download. You can download it later from Settings."))
                .color(t.text_dim),
        )
        .wrap(),
    );
}

/// After Enable Lens Corrections was ticked on photo `id`: the photos to look up again, those of `id` and the
/// selection that now have corrections on and no profile. With Auto Sync off only `id` was changed, so the other
/// selected photos are left alone unless their corrections were already on.
pub fn to_look_up(session: &lightcraft_engine::Session, id: PhotoId) -> Vec<PhotoId> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in std::iter::once(id).chain(session.selection.ids.iter().copied()) {
        if seen.insert(t) && session.catalog.photo(t).is_some_and(|p| p.embedded_lens.is_none() && p.develop.optics.lens_profile) {
            out.push(t);
        }
    }
    out
}

/// What a lookup's results belong to: the library, the lens database in use, how often its files were replaced and how
/// many choices were remembered. Results for another key are stale.
pub(crate) type LookupKey = (u64, u64, u64, u64);

pub(crate) fn lookup_key(app: &LightcraftApp) -> LookupKey {
    (app.session.library_generation(), lens_profiles::generation(), lens_profiles::replacements(), lens_profiles::choices_added())
}

/// Whether this lookup also reads the photos that have a database profile or no lens name
/// ([`lens_refresh::missing`]'s `again`): only when the database's files were replaced since the last lookup, not at
/// every start or library switch, or when a choice was remembered ([`lens_profiles::replaced_by_choices`]) and not
/// forgotten again before the lookup could start: a Choose and a Forget while a lookup ran leave the profiles the
/// choice gave as they are.
pub(crate) fn look_up_again(last: Option<LookupKey>, key: LookupKey, remembered: bool) -> bool {
    last.map_or(key.2 > 0, |last| last.2 != key.2 || (last.3 != key.3 && remembered))
}

/// Look the library's raws up again when the database changed, the library changed, or photos asked for it.
fn refresh(app: &mut LightcraftApp) {
    refresh_at(app, Instant::now(), start_batch);
}

fn refresh_at(app: &mut LightcraftApp, now: Instant, start: impl FnOnce(&mut LightcraftApp, &mut Lookup) -> Result<(), String>) {
    let key = lookup_key(app);
    app.ui.lens_lookup_queue(key.0);
    if let Some(job) = &mut app.lens_lookup {
        if job.key != key && !job.guard.is_cancelled() {
            job.guard.set_cancellable(false);
            // Only invalidation can put this request back. Freeze cancellation before checking the flag.
            if !job.cancel.swap(true, Relaxed) && job.key.0 == key.0 {
                match job.explicit.take() {
                    Some(ExplicitLookup::Missing { mut ids, committed_local }) => {
                        app.ui.lens_lookup_ids.append(&mut ids);
                        app.ui.lens_lookup_committed_local = committed_local;
                    }
                    Some(ExplicitLookup::ReplaceLocal(mut ids)) => app.ui.lens_replacement_ids.append(&mut ids),
                    None => {}
                }
            }
        }
        if app.tasks.is_running(LABEL) {
            job.guard.progress(job.done.load(Relaxed) as u64, job.total);
            return;
        }
    }
    if let Some(job) = app.lens_lookup.take()
        && job.key == key
    {
        if !job.guard.is_cancelled() && !job.plan.is_empty() {
            if let Some(delay) = job.retry_at.and_then(|at| at.checked_duration_since(now)).filter(|d| !d.is_zero()) {
                if let Some(ctx) = &app.tasks.repaint {
                    ctx.request_repaint_after(delay);
                }
                app.lens_lookup = Some(job);
                return;
            }
            launch_batch(app, job, now, start);
            return;
        }
        if job.failed {
            let message = match job.explicit {
                None => crate::i18n::tr_format!(
                    "Could not save the lens profile lookup ({found} found). Reopen the library to try again.",
                    found = job.found
                ),
                Some(ExplicitLookup::Missing { .. }) => crate::i18n::tr_format!(
                    "Could not save the lens profile lookup ({found} found). For photos still missing a profile, turn Enable Lens Corrections off and back on to try again.",
                    found = job.found
                ),
                Some(ExplicitLookup::ReplaceLocal(_)) => crate::i18n::tr_format!(
                    "Could not save the lens profile lookup ({found} found). Select the affected photos and choose Photo → Reload from Disk to try again.",
                    found = job.found
                ),
            };
            app.toast_error_now(message);
        } else if job.read_failed && !job.guard.is_cancelled() {
            app.toast_error_now(crate::i18n::tr(
                "Could not read every file for the lens profile lookup. Select the affected photos and choose Photo → Reload from Disk to try again.",
            ));
        } else if let Some(ctx) = app.tasks.repaint.clone() {
            match job.found {
                0 => {}
                1 => app.toast(&ctx, crate::i18n::tr("1 photo got its lens profile")),
                n => app.toast(&ctx, crate::i18n::tr_format!("{n} photos got their lens profile", n = n)),
            }
        }
    }
    let mut sweep = app.ui.lens_refreshed != Some(key);
    if !sweep && app.ui.lens_lookup_ids.is_empty() && app.ui.lens_replacement_ids.is_empty() {
        return;
    }
    let again = sweep && look_up_again(app.ui.lens_refreshed, key, lightcraft_engine::lens_memory::len() > 0);
    // A replacement can arrive after a reload queued the explicit lookup, including during a sweep.
    if again && !app.ui.lens_lookup_committed_local.is_empty() {
        let committed_local = std::mem::take(&mut app.ui.lens_lookup_committed_local);
        app.ui.lens_lookup_ids.retain(|id| !committed_local.contains(id));
        app.ui.lens_replacement_ids.extend(committed_local);
    }
    // A cancelled automatic sweep is still considered for this opening, so it won't restart on the next frame.
    app.ui.lens_refreshed = Some(key);
    let Some(probe) = recheck::file_probe(&app.session) else { return };
    let Some(db) = lens_profiles::database() else { return };
    let (plan, explicit) = loop {
        // Keep Local replacements separate from the sweep and ordinary requests.
        let explicit = if sweep {
            None
        } else if !app.ui.lens_replacement_ids.is_empty() {
            // A photo added to My Photos after the sweep was planned still needs its explicit replacement.
            Some(ExplicitLookup::ReplaceLocal(std::mem::take(&mut app.ui.lens_replacement_ids)))
        } else if !app.ui.lens_lookup_ids.is_empty() {
            Some(ExplicitLookup::Missing {
                ids: std::mem::take(&mut app.ui.lens_lookup_ids),
                committed_local: std::mem::take(&mut app.ui.lens_lookup_committed_local),
            })
        } else {
            return;
        };
        let (ids, again) = match &explicit {
            None => (None, again),
            Some(ExplicitLookup::Missing { ids, .. }) => (Some(ids.as_slice()), false),
            Some(ExplicitLookup::ReplaceLocal(ids)) => (Some(ids.as_slice()), true),
        };
        match lens_refresh::Plan::new(&mut app.session, &db, ids, again) {
            Ok(plan) if !plan.is_empty() => break (plan, explicit),
            Ok(_) => sweep = false,
            Err(e) => {
                log::warn!("lens profile lookup: {e}");
                app.toast_error_now(crate::i18n::tr("Could not prepare the lens profile lookup."));
                return;
            }
        }
    };
    let total = plan.len() as u64;
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = app.session.activity.start("lensLookup", LABEL, Cancel::Flag(cancel.clone()));
    guard.progress(0, total);
    let job = Lookup {
        key,
        explicit,
        plan,
        probe,
        guard,
        cancel,
        done: Arc::new(AtomicUsize::new(0)),
        total,
        found: 0,
        failed: false,
        read_failed: false,
        retry_at: None,
    };
    launch_batch(app, job, now, start);
}

fn launch_batch(app: &mut LightcraftApp, mut job: Lookup, now: Instant, start: impl FnOnce(&mut LightcraftApp, &mut Lookup) -> Result<(), String>) {
    match start(app, &mut job) {
        Ok(()) => job.retry_at = None,
        Err(e) => {
            log::warn!("{e}");
            if job.retry_at.is_some() {
                let message = match job.explicit {
                    None => crate::i18n::tr_format!(
                        "Could not finish looking up lens profiles ({found} found). Reopen the library to try again.",
                        found = job.found
                    ),
                    Some(ExplicitLookup::Missing { .. }) => crate::i18n::tr_format!(
                        "Could not finish looking up lens profiles ({found} found). For photos still missing a profile, turn Enable Lens Corrections off and back on to try again.",
                        found = job.found
                    ),
                    Some(ExplicitLookup::ReplaceLocal(_)) => crate::i18n::tr_format!(
                        "Could not finish looking up lens profiles ({found} found). Select the affected photos and choose Photo → Reload from Disk to try again.",
                        found = job.found
                    ),
                };
                app.toast_error_now(message);
                return;
            }
            job.retry_at = Some(now + START_RETRY_DELAY);
            app.toast_error_now(crate::i18n::tr("Could not start looking up lens profiles. Retrying shortly."));
            if let Some(ctx) = &app.tasks.repaint {
                ctx.request_repaint_after(START_RETRY_DELAY);
            }
        }
    }
    app.lens_lookup = Some(job);
}

fn start_batch(app: &mut LightcraftApp, job: &mut Lookup) -> Result<(), String> {
    let (key, probe, done, cancel) = (job.key, job.probe.clone(), job.done.clone(), job.cancel.clone());
    let explicit = job.explicit.is_some();
    let finish = move |app: &mut LightcraftApp, _: &egui::Context, (results, read_failed)| {
        // A library switch or database reload makes the whole batch stale. Cancellation alone
        // still keeps every finished read, including reads that were in progress when asked to stop.
        if lookup_key(app) != key {
            return;
        }
        let Some(job) = &mut app.lens_lookup else { return };
        job.guard.progress(job.done.load(Relaxed) as u64, job.total);
        job.read_failed |= read_failed;
        match job.plan.apply(&mut app.session, results) {
            Ok(found) => {
                job.found += found.len();
                if job.plan.is_empty() {
                    job.explicit = None;
                } else if let Some(ExplicitLookup::Missing { committed_local, .. }) = &mut job.explicit {
                    committed_local.extend(found.into_iter().filter(|id| {
                        app.session
                            .catalog
                            .photo(*id)
                            .is_some_and(|p| p.local && p.embedded_lens.as_deref().is_some_and(|l| l.source == LensSource::Database))
                    }));
                }
            }
            Err(e) => {
                log::warn!("lens profile lookup: {e}");
                job.failed = true;
                job.cancel.store(true, Relaxed);
            }
        }
    };
    job.plan.try_start_batch(|batch| {
        let work = move || {
            let results = lens_refresh::probe_batch(&probe, batch, &done, &cancel);
            // Cancelled batches also return errors for files they never attempted.
            let read_failed =
                explicit && !cancel.load(Relaxed) && results.iter().any(|(_, result)| !matches!(result, Ok(info) if info.preview_only.is_none()));
            (results, read_failed)
        };
        crate::tasks::spawn(app, LABEL, None, work, finish)
    })
}

/// The database's name for a lens, remembered per lens and database (the panel asks every frame; a search scores
/// every lens in the database).
fn database_name(camera: &str, lens: &str) -> Option<String> {
    type Key = (String, String, u64);
    thread_local! {
        static LAST: std::cell::RefCell<Option<(Key, Option<String>)>> = const { std::cell::RefCell::new(None) };
    }
    let key = (camera.to_string(), lens.to_string(), lens_profiles::generation());
    LAST.with(|last| {
        if let Some((k, name)) = last.borrow().as_ref()
            && *k == key
        {
            return name.clone();
        }
        let name = lens_profiles::database().and_then(|db| lens_profiles::profile_name(&db, camera, lens));
        *last.borrow_mut() = Some((key, name.clone()));
        name
    })
}

/// The profile a person chose by hand for photo `p`'s camera and lens specification, when `in_database` says the
/// database in use has it. It is a suggestion for `p`, not the profile `p` has: the catalog only records that a
/// correction came from the database ([`lightcraft_develop::LensSource::Database`]), and that may be another profile's
/// (its lookup is pending or failed, or it kept the one it had).
fn remembered_for(p: &lightcraft_catalog::Photo, in_database: impl Fn(&str) -> bool) -> Option<String> {
    let key = lightcraft_engine::lens_memory::LensKey::spec(&p.meta.camera, &p.meta.lens)?;
    lightcraft_engine::lens_memory::get(&key).filter(|name| in_database(name))
}

/// What the Optics panel's Lens Profile dropdown shows for a photo.
#[derive(Debug, PartialEq)]
pub(crate) enum Picked {
    /// The profile chosen for the photo by hand: the field's value.
    Chosen(String),
    /// Only the one remembered from an earlier choice for its camera and lens specification ([`remembered_for`]): the
    /// field has no value, its placeholder names it, and choosing it from the list applies it.
    Suggested(String),
    /// Neither: a profile the database found by itself, the file's own, or none.
    Nothing,
}

/// What the Lens Profile dropdown shows for photo `p`.
pub(crate) fn picked_profile(p: &lightcraft_catalog::Photo, in_database: impl Fn(&str) -> bool) -> Picked {
    match p.embedded_lens.as_deref().map(|l| l.source) {
        Some(LensSource::Chosen) => Picked::Chosen(p.meta.lens.trim().to_string()),
        Some(LensSource::Database) => remembered_for(p, in_database).map_or(Picked::Nothing, Picked::Suggested),
        _ => Picked::Nothing,
    }
}

/// What the Optics panel says about photo `p`, whose correction the database gave. With a choice remembered for its
/// camera and lens, the profile isn't named: the choice is said to be one, apart from what the photo has.
fn database_readout(p: &lightcraft_catalog::Photo, in_database: impl Fn(&str) -> bool) -> String {
    match remembered_for(p, in_database) {
        Some(name) => crate::i18n::tr_format!("Profile: from the lens database. Your earlier choice for this lens: {}", name),
        None => {
            let name = database_name(&p.meta.camera, &p.meta.lens).unwrap_or_else(|| p.meta.lens.trim().to_string());
            crate::i18n::tr_format!("Profile: {} (lens database)", name)
        }
    }
}

/// What the Optics panel says about photo `p`'s lens profile: which one is loaded and from where, or why there is
/// none.
pub fn readout(app: &LightcraftApp, p: &lightcraft_catalog::Photo) -> String {
    match p.embedded_lens.as_deref().map(|l| l.source) {
        Some(LensSource::File) => crate::i18n::tr("Profile: from the file (the camera's own correction)").to_string(),
        Some(LensSource::Chosen) => crate::i18n::tr_format!("Profile: {} (chosen)", p.meta.lens.trim()),
        Some(LensSource::Database) => {
            let db = lens_profiles::database();
            database_readout(p, |name| db.as_ref().is_some_and(|db| lens_profiles::has_profile_named(db, name)))
        }
        None => {
            use lens_refresh::NoProfile;
            let reason = lens_refresh::no_profile_reason(p);
            match reason {
                // (no download changes these: they come first, so the panel says the same in every state)
                Some(NoProfile::RenderedImage) => {
                    crate::i18n::tr("Lens profiles apply to raw files only. Any correction the camera made is already in this image.").to_string()
                }
                Some(NoProfile::PreviewOnly) => {
                    crate::i18n::tr("Lens profiles apply to raws LightCraft develops. This one is shown from its embedded preview.").to_string()
                }
                Some(NoProfile::Video) => crate::i18n::tr("Lens profiles apply to photos only.").to_string(),
                _ if app.session.lensfun.running() => crate::i18n::tr("Downloading the lens database…").to_string(),
                _ if matches!(app.session.lensfun.state(), lensfun_download::State::Failed(_)) && lens_profiles::database().is_none() => {
                    crate::i18n::tr("The lens database could not be downloaded. LightCraft tries again the next time it starts.").to_string()
                }
                Some(NoProfile::NoLens) => crate::i18n::tr("This file names no lens.").to_string(),
                Some(NoProfile::NotFound(lens)) => crate::i18n::tr_format!("No lens profile found for {}.", lens),
                None => String::new(),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::Picked;
    use crate::{LightcraftApp, Services};
    use lightcraft_develop::{EmbeddedLens, LensSource};

    pub(crate) fn retry_a_failed_spawn(app: &mut LightcraftApp) {
        use super::{LABEL, START_RETRY_DELAY, refresh_at, start_batch};
        use std::sync::atomic::Ordering::Relaxed;
        use web_time::Instant;

        let job = app.lens_lookup.as_ref().unwrap();
        let (remaining, done, found) = (job.plan.len(), job.done.load(Relaxed), job.found);
        assert!(done > 0 && found > 0);
        let now = Instant::now();
        let mut unstarted = Vec::new();
        refresh_at(app, now, |_, job| {
            job.plan.try_start_batch(|batch| {
                unstarted = batch;
                Err("injected spawn failure".into())
            })
        });
        assert!(!app.tasks.is_running(LABEL));
        assert!(app.ui.toast.as_ref().unwrap().0.contains("Retrying"));
        let job = app.lens_lookup.as_ref().unwrap();
        assert_eq!((job.plan.len(), job.done.load(Relaxed), job.found), (remaining, done, found));
        refresh_at(app, now, |_, _| panic!("retried before the delay"));
        refresh_at(app, now + START_RETRY_DELAY, |app, job| {
            assert_eq!(job.plan.try_start_batch(Err), Err(unstarted));
            start_batch(app, job)
        });
        assert!(app.tasks.is_running(LABEL));
        assert!(app.lens_lookup.as_ref().unwrap().plan.len() < remaining);
    }

    pub(crate) fn exhaust_start_retry(app: &mut LightcraftApp) {
        use super::{START_RETRY_DELAY, refresh_at};
        use web_time::Instant;

        let now = Instant::now();
        let fail = |_: &mut LightcraftApp, _: &mut super::Lookup| Err("injected spawn failure".into());
        refresh_at(app, now, fail);
        assert!(app.ui.toast.as_ref().unwrap().0.contains("Retrying"));
        refresh_at(app, now + START_RETRY_DELAY, fail);
        assert!(app.lens_lookup.is_none());
    }

    /// The Optics panel says which profile is loaded and from where, or why there is none.
    #[test]
    fn the_optics_readout_names_the_profile_or_the_lens_without_one() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let id = app.session.active().expect("a photo");
        let mut p = (**app.session.catalog.photo(id).expect("the photo")).clone();
        p.meta.lens = "EF35mm f/1.4L II USM".into();
        p.embedded_lens = None;
        p.kind = lightcraft_catalog::MediaKind::Raw;
        assert_eq!(super::readout(&app, &p), "No lens profile found for EF35mm f/1.4L II USM.");
        // a choice is remembered for the camera and lens of a photo that has a correction from the database
        let mut by_spec = p.clone();
        (by_spec.meta.camera, by_spec.meta.lens) = ("Readoutcam RC-1".into(), "24.0-70.0 mm f/2.8".into());
        by_spec.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Database, ..Default::default() }));
        let key = lightcraft_engine::lens_memory::LensKey::spec("Readoutcam RC-1", "24.0-70.0 mm f/2.8").unwrap();
        lightcraft_engine::lens_memory::remember(key, "Readoutcam 24-70mm f/2.8E").unwrap();
        assert_eq!(super::remembered_for(&by_spec, |_| true).as_deref(), Some("Readoutcam 24-70mm f/2.8E"));
        // a database without that profile gave the photo another one: the panel doesn't claim the remembered name
        assert_eq!(super::remembered_for(&by_spec, |_| false), None);
        // (with no database here the readout is the database's, not the remembered name; LIGHTCRAFT_LENSFUN_DIR may be set)
        let r = super::readout(&app, &by_spec);
        assert!(r.ends_with(" (lens database)") && !r.contains("earlier choice"), "{r}");
        // the photo's correction may be another profile's (here one that only corrects vignetting): the remembered
        // choice is named as a choice, never as the profile the photo has
        let mut other = by_spec.clone();
        let vignette = Some(lightcraft_develop::EmbeddedVignette::default());
        other.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Database, vignette, ..Default::default() }));
        let r = super::database_readout(&other, |_| true);
        let (profile, choice) = r.split_once(". ").expect("the profile, then the choice");
        assert!(!profile.contains("Readoutcam") && choice.contains("earlier choice") && choice.contains("Readoutcam 24-70mm f/2.8E"), "{r}");
        // the dropdown only suggests it too; a database without it, or a profile the database found by itself, leaves
        // its usual placeholder
        assert_eq!(super::picked_profile(&other, |_| true), Picked::Suggested("Readoutcam 24-70mm f/2.8E".into()));
        assert_eq!(super::picked_profile(&by_spec, |_| false), Picked::Nothing);
        let mut found = by_spec.clone();
        found.meta.camera = "Readoutcam RC-2".into();
        assert_eq!(super::picked_profile(&found, |_| true), Picked::Nothing);
        let mut chosen = by_spec.clone();
        chosen.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..Default::default() }));
        chosen.meta.lens = "Readoutcam 70-200mm".into();
        assert_eq!(super::picked_profile(&chosen, |_| false), Picked::Chosen("Readoutcam 70-200mm".into()));
        // a JPEG or HEIF the camera made takes no profile: it doesn't say none was found for its lens
        (p.kind, p.format) = (lightcraft_catalog::MediaKind::Image, "JPG".into());
        assert_eq!(super::readout(&app, &p), lightcraft_engine::cmd::lens_refresh::NoProfile::RenderedImage.message());
        (p.kind, p.format) = (lightcraft_catalog::MediaKind::Raw, "CR3".into());
        p.meta.lens.clear();
        assert_eq!(super::readout(&app, &p), "This file names no lens.");
        p.embedded_lens = Some(Box::default());
        assert_eq!(super::readout(&app, &p), "Profile: from the file (the camera's own correction)");
        p.meta.lens = "EF70-200mm f/2.8L IS II USM".into();
        p.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Database, ..Default::default() }));
        // the database's name for it, or the file's own without a database (LIGHTCRAFT_LENSFUN_DIR may be set)
        let r = super::readout(&app, &p);
        assert!(r.starts_with("Profile: ") && r.contains("70-200mm f/2.8L IS II USM") && r.ends_with(" (lens database)"), "{r}");
    }

    /// A profile chosen by hand (issue #1049) is named as chosen, by the name the photo's Lens field now carries.
    #[test]
    fn the_optics_readout_names_a_chosen_profile() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let id = app.session.active().expect("a photo");
        let mut p = (**app.session.catalog.photo(id).expect("the photo")).clone();
        p.meta.lens = "Canon EF-S 18-55mm f/3.5-5.6".into();
        p.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..Default::default() }));
        assert_eq!(super::readout(&app, &p), "Profile: Canon EF-S 18-55mm f/3.5-5.6 (chosen)");
    }

    /// A first-run download that failed says so, instead of "no profile" for every lens.
    #[test]
    fn a_failed_download_is_named_in_the_optics_readout() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let id = app.session.active().expect("a photo");
        let mut p = (**app.session.catalog.photo(id).expect("the photo")).clone();
        p.meta.lens = "EF35mm f/1.4L II USM".into();
        p.embedded_lens = None;
        // a raw: a rendered image's reason doesn't depend on the database, so it says the same either way
        (p.kind, p.format) = (lightcraft_catalog::MediaKind::Raw, "CR3".into());
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("lc-lens-db-failed-{}-{unique}", std::process::id()));
        // (the download stages its files beside the database folder: both live in this test's own folder)
        let dir = root.join("lensfun");
        // nothing listens on port 1: the download fails at once, without the network
        let activity = app.session.activity.clone();
        app.session
            .lensfun
            .start(&dir, vec!["http://127.0.0.1:1/db".into()], lightcraft_engine::lensfun_download::FILES, &activity)
            .expect("started");
        let t0 = std::time::Instant::now();
        while app.session.lensfun.running() && t0.elapsed() < std::time::Duration::from_secs(60) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(matches!(app.session.lensfun.state(), lightcraft_engine::lensfun_download::State::Failed(_)), "{:?}", app.session.lensfun.state());
        if lightcraft_engine::lens_profiles::database().is_none() {
            assert_eq!(super::readout(&app, &p), "The lens database could not be downloaded. LightCraft tries again the next time it starts.");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
