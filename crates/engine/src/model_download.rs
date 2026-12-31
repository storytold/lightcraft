//! Downloading a denoise model explicitly requested after showing its terms.
//!
//! The transfer is [`lightcraft_fetch`] (pure-Rust HTTPS with resume, size and SHA-256 checks), on a background thread,
//! so the UI never waits for the network. Only a model listed in [`lightcraft_denoise::known::Download`] can be fetched:
//! the address and hash come from our pinned catalog or the user's model catalog, and no token is sent with it. What arrives
//! matches the model's recorded size and SHA-256 or it is thrown away; it then waits in a staging folder until the model
//! is installed (`denoise.models.install`, or by itself once the user has accepted the model's terms in the download).
//!
//! Failure is a message, never a panic: no network, a stalled or truncated transfer, a full disk, a file that is not the
//! one expected, and a panic inside the thread itself all end as [`State::Failed`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::activity::{Activity, Cancel, TaskHandle, Unit};

use lightcraft_denoise::known::Download;
use lightcraft_denoise::manifest::DenoiserManifest;

/// The folder inside the models folder where a downloaded file waits to be installed. Its name starts with a dot, so it
/// can never be a model's own folder (ids start with a letter or digit).
pub const STAGING: &str = ".downloads";

/// The catalog entry whose terms were accepted for this transfer.
#[derive(Debug, PartialEq)]
pub(crate) struct ApprovedDownload {
    pub spec: Download,
    pub manifest: DenoiserManifest,
    pub entry: Option<&'static str>,
}

/// Where a download stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Fetching (`bytes` of `total` so far); the file is checked as the last step.
    Running {
        bytes: u64,
        total: u64,
    },
    /// Fetched and verified against `approved`, waiting in the staging folder at `path` to be installed.
    Done {
        path: PathBuf,
        approved: Arc<ApprovedDownload>,
    },
    /// Installed and in use: nothing more to do but tell the user.
    Installing,
    Installed,
    Failed(String),
    Cancelled,
}

/// Delete a staged file that is no longer wanted. `None` when it is gone (also when it was never there), else what to tell
/// the user: the job must not be recorded as cancelled while its file is still in the staging folder.
fn delete_staged(path: &Path) -> Option<String> {
    match std::fs::remove_file(path) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("the download was cancelled, but its file could not be deleted ({e}): remove {} yourself", path.display())),
    }
}

struct Shared {
    state: Mutex<State>,
    cancel: Arc<AtomicBool>,
    /// The download's row in the activity stack.
    task: Option<TaskHandle>,
}

impl Shared {
    fn new(total: u64) -> Self {
        Shared { state: Mutex::new(State::Running { bytes: 0, total }), cancel: Arc::new(AtomicBool::new(false)), task: None }
    }

    fn set(&self, s: State) {
        if let (State::Running { bytes, total }, Some(task)) = (&s, &self.task) {
            task.progress(*bytes, *total);
        }
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = s;
    }

    fn get(&self) -> State {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ask the thread to stop; the state it was in. Under the state's lock, so a download either is
    /// [`State::Done`] here or sees the request in [`Shared::finish`].
    fn stop(&self) -> State {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.cancel.store(true, Ordering::Relaxed);
        state.clone()
    }

    /// The file `staged` has arrived and been checked: `done`, unless it was cancelled during the
    /// check, when the transfer no longer looks at the request.
    fn finish(&self, staged: &Path, done: State) {
        // the row's ✕ sets the request without the lock: one accepted before this is seen below, a later one is refused
        if let Some(task) = &self.task {
            task.set_cancellable(false);
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = if self.cancel.load(Ordering::Relaxed) { delete_staged(staged).map_or(State::Cancelled, State::Failed) } else { done };
    }
}

/// The downloads of one session, by model id.
#[derive(Default)]
pub struct Downloads {
    jobs: HashMap<String, Arc<Shared>>,
}

impl Downloads {
    /// Start fetching `spec` into `<models dir>/.downloads/`. Different models can download side by side; the same
    /// one is started once, and not again while it is being installed.
    /// The activity stack shows it (as `name`) until the thread ends; its ✕ stops it like [`Downloads::discard`].
    pub fn start(&mut self, approved: ApprovedDownload, models_dir: &Path, activity: &Activity) -> Result<(), String> {
        let spec = &approved.spec;
        match self.jobs.get(&spec.id).map(|j| j.get()) {
            Some(State::Running { .. }) => return Err("that model is already downloading".into()),
            // the installation holds the staged file by its path: a second job must not be able to delete it
            Some(State::Installing) => return Err("that model is being installed".into()),
            _ => {}
        }
        let staging = models_dir.join(STAGING);
        std::fs::create_dir_all(&staging).map_err(|e| format!("could not create the download folder: {e}"))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let task = activity.start("download", "Downloading model", Cancel::Flag(cancel.clone()));
        task.set_unit(Unit::Bytes);
        task.detail(&approved.manifest.name);
        task.progress(0, spec.size_bytes);
        let total = spec.size_bytes;
        let shared = Arc::new(Shared { state: Mutex::new(State::Running { bytes: 0, total }), cancel, task: Some(task.handle()) });
        let worker = shared.clone();
        let id = spec.id.clone();
        let approved = Arc::new(approved);
        std::thread::Builder::new()
            .name("denoise-model-download".into())
            .spawn(move || {
                // the row goes when the thread ends, however it ends
                let _task = task;
                let mirror = approved.spec.url.clone();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(approved, &mirror, &staging, &worker)));
                if outcome.is_err() {
                    worker.set(State::Failed("the download stopped unexpectedly".into()));
                }
            })
            .map_err(|e| format!("could not start the download: {e}"))?;
        self.jobs.insert(id, shared);
        Ok(())
    }

    /// Every download this session has started and not discarded, by model id.
    pub fn snapshot(&self) -> Vec<(String, State)> {
        let mut all: Vec<_> = self.jobs.iter().map(|(id, j)| (id.clone(), j.get())).filter(|(_, s)| *s != State::Cancelled).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    pub fn running(&self) -> bool {
        self.jobs.values().any(|j| matches!(j.get(), State::Running { .. }))
    }

    /// Stop a running download, or discard a finished one (its staged file is deleted; if that fails the job stays, as
    /// [`State::Failed`] with the reason). `true` if there was one.
    pub fn discard(&mut self, id: &str) -> bool {
        let Some(job) = self.jobs.get(id) else { return false };
        match job.stop() {
            // the thread notices, deletes the partial file and marks itself cancelled
            State::Running { .. } | State::Installing => {}
            State::Done { path, .. } => match delete_staged(&path) {
                None => {
                    self.jobs.remove(id);
                }
                // the file is still there: say so instead of forgetting it
                Some(failed) => job.set(State::Failed(failed)),
            },
            State::Installed | State::Failed(_) | State::Cancelled => {
                self.jobs.remove(id);
            }
        }
        true
    }

    /// Downloads that have arrived and been checked, ready to install with their approved terms.
    pub fn finished(&self) -> Vec<(String, PathBuf, Arc<ApprovedDownload>)> {
        let mut out: Vec<_> = self
            .jobs
            .iter()
            .filter_map(|(id, j)| match j.get() {
                State::Done { path, approved } => Some((id.clone(), path, approved)),
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Record how installing a finished download went (`Installed` or `Failed`).
    pub fn set_outcome(&mut self, id: &str, state: State) {
        match self.jobs.get(id) {
            Some(j) => j.set(state),
            None => {
                let j = Shared::new(0);
                j.set(state);
                self.jobs.insert(id.to_string(), Arc::new(j));
            }
        }
    }
}

impl Drop for Downloads {
    /// Quitting while a download runs stops it instead of leaving it behind.
    fn drop(&mut self) {
        for job in self.jobs.values() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        let started = web_time::Instant::now();
        while self.running() && started.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// What went wrong, in words the user can act on.
#[cfg(not(target_arch = "wasm32"))]
fn explain(e: &lightcraft_fetch::DownloadError) -> String {
    use lightcraft_fetch::DownloadError;
    match e {
        DownloadError::AllMirrorsFailed { errors, .. } => {
            let detail: String = errors.join("; ").chars().take(300).collect();
            format!("could not download the model ({detail}): check the internet connection, or get the file from its page and add it yourself")
        }
        other => other.to_string(),
    }
}

/// Fetch `spec` from its exact URL into `staging`, check it and leave it there.
#[cfg(not(target_arch = "wasm32"))]
fn fetch(spec: &Download, mirror: &str, staging: &Path, shared: &Shared) -> Result<(), lightcraft_fetch::DownloadError> {
    let file = lightcraft_fetch::FileSpec { name: &spec.file_name, size: Some(spec.size_bytes), sha256: Some(&spec.sha256), max: spec.size_bytes };
    lightcraft_fetch::download_url(&file, mirror, staging, &lightcraft_fetch::Options::default(), &shared.cancel, &mut |p| {
        shared.set(State::Running { bytes: p.done.min(spec.size_bytes), total: spec.size_bytes });
    })
}

#[cfg(target_arch = "wasm32")]
fn fetch(_: &Download, _: &str, _: &Path, _: &Shared) -> Result<(), String> {
    Err("the web build downloads no models".into())
}

/// The whole job: reuse a verified earlier copy, else fetch, check and stage. Always ends in a final [`State`].
fn run(approved: Arc<ApprovedDownload>, mirror: &str, staging: &Path, shared: &Shared) {
    let spec = &approved.spec;
    let target = staging.join(&spec.file_name);
    let part = staging.join(format!("{}.part", spec.file_name));
    match fetch(spec, mirror, staging, shared) {
        Ok(()) => shared.finish(&target, State::Done { path: target.clone(), approved }),
        #[cfg(not(target_arch = "wasm32"))]
        Err(lightcraft_fetch::DownloadError::Cancelled) => {
            let _ = std::fs::remove_file(&part);
            shared.set(State::Cancelled);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Err(e) => {
            shared.set(State::Failed(explain(&e)));
        }
        #[cfg(target_arch = "wasm32")]
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            shared.set(State::Failed(e));
        }
    }
}

#[cfg(test)]
pub(crate) fn approved_fixture(id: &str, bytes: &[u8]) -> ApprovedDownload {
    let spec = Download {
        id: id.into(),
        url: format!("https://example.invalid/m/{id}.onnx"),
        file_name: format!("{id}.onnx"),
        size_bytes: bytes.len() as u64,
        sha256: lightcraft_denoise::hash::sha256_hex(bytes),
    };
    let mut manifest = crate::tests::denoise::manifest(id);
    manifest.name = "Test Model".into();
    manifest.licence.name = "Approved test licence".into();
    manifest.sha256 = Some(spec.sha256.clone());
    manifest.size_bytes = Some(spec.size_bytes);
    ApprovedDownload { spec, manifest, entry: None }
}

// Two stacked cfgs (not `all(test, …)`): clippy only recognises a plain `cfg(test)`
// module as test code, so the `allow-*-in-tests` settings in clippy.toml apply to its helpers.
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-denoise-dl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A local server that answers every request with `status` and `body` (the whole file, no ranges).
    fn serve(status: &'static str, body: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/m", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
                let _ = s.write_all(&body);
            }
        });
        base
    }

    /// A local server that sends `body` a few kilobytes at a time: a download that keeps running for a while.
    fn serve_slowly(body: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/m", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
                for chunk in body.chunks(4096) {
                    if s.write_all(chunk).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });
        base
    }

    /// Poll until `done` holds (or fail after 10 s).
    fn wait(what: &str, done: impl Fn() -> bool) {
        let t = std::time::Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_running_download_shows_in_activity_and_cancels() {
        use crate::activity::{Activity, Unit};
        let dir = scratch("activity");
        let bytes: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
        let mut approved = approved_fixture("test-model", &bytes);
        approved.spec.url = format!("{}/{}", serve_slowly(bytes), approved.spec.file_name);
        let activity = Activity::default();
        let mut d = Downloads::default();
        d.start(approved, &dir, &activity).unwrap();
        let rows = activity.list();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].detail.as_str()), ("download", "Downloading model", "Test Model"));
        assert_eq!((rows[0].unit, rows[0].total), (Unit::Bytes, 400_000));
        assert!(rows[0].cancellable);
        activity.cancel(rows[0].id).unwrap();
        wait("the download never stopped", || !d.running());
        assert_eq!(d.jobs["test-model"].get(), State::Cancelled);
        wait("the row stayed", || activity.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetches_checks_and_stages_a_file() {
        let dir = scratch("ok");
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let (staging, approved) = (dir.join(STAGING), Arc::new(approved_fixture("test-model", &bytes)));
        std::fs::create_dir_all(&staging).unwrap();
        let mirror = serve("200 OK", bytes.clone());
        let shared = Shared::new(approved.spec.size_bytes);
        run(approved.clone(), &mirror, &staging, &shared);
        let State::Done { path, approved: finished } = shared.get() else { panic!("{:?}", shared.get()) };
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(finished, approved);
        assert!(!staging.join("test-model.onnx.part").exists());
        // asked again with the copy still staged: no fetch needed (nothing listens there)
        let again = Shared::new(approved.spec.size_bytes);
        run(approved, "http://127.0.0.1:1/m", &staging, &again);
        assert!(matches!(again.get(), State::Done { .. }), "{:?}", again.get());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_does_not_match_is_thrown_away() {
        let dir = scratch("bad");
        let staging = dir.join(STAGING);
        std::fs::create_dir_all(&staging).unwrap();
        // the right size and the wrong content
        let approved = Arc::new(approved_fixture("test-model", &[7u8; 5000]));
        let shared = Shared::new(approved.spec.size_bytes);
        run(approved, &serve("200 OK", vec![8u8; 5000]), &staging, &shared);
        assert!(matches!(shared.get(), State::Failed(_)), "{:?}", shared.get());
        // nothing is left behind: not the file, not a partial one
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreachable_or_refusing_server_is_a_message() {
        let dir = scratch("down");
        let staging = dir.join(STAGING);
        std::fs::create_dir_all(&staging).unwrap();
        let approved = Arc::new(approved_fixture("test-model", b"abc"));
        for mirror in ["http://127.0.0.1:1/m".to_string(), serve("404 Not Found", b"not found".to_vec())] {
            let shared = Shared::new(3);
            run(approved.clone(), &mirror, &staging, &shared);
            let State::Failed(why) = shared.get() else { panic!("{:?}", shared.get()) };
            assert!(why.contains("internet connection"), "{why}");
        }
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_download_leaves_nothing() {
        let dir = scratch("cancel");
        let staging = dir.join(STAGING);
        std::fs::create_dir_all(&staging).unwrap();
        let approved = Arc::new(approved_fixture("test-model", b"abc"));
        let shared = Shared::new(3);
        shared.cancel.store(true, Ordering::Relaxed);
        run(approved, &serve("200 OK", b"abc".to_vec()), &staging, &shared);
        assert_eq!(shared.get(), State::Cancelled);
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cancelled after the last byte, while the file is checked: nothing is left to install.
    #[test]
    fn a_download_cancelled_during_its_check_is_not_done() {
        let dir = scratch("cancel-late");
        let approved = Arc::new(approved_fixture("test-model", b"abc"));
        // already whole in the staging folder: the fetch only checks it and never looks at the request
        std::fs::write(dir.join(&approved.spec.file_name), b"abc").unwrap();
        let shared = Shared::new(3);
        shared.stop();
        run(approved, "http://127.0.0.1:1/m", &dir, &shared);
        assert_eq!(shared.get(), State::Cancelled);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cancelled download whose file cannot be deleted is not recorded as cancelled (and so hidden): the user is told.
    #[test]
    fn a_staged_file_that_cannot_be_deleted_is_reported() {
        let dir = scratch("undeletable");
        // a folder in the file's place: removing it as a file fails
        let staged = dir.join("staged.onnx");
        std::fs::create_dir_all(&staged).unwrap();
        let shared = Shared::new(3);
        shared.stop();
        shared.finish(&staged, State::Installed);
        let State::Failed(why) = shared.get() else { panic!("{:?}", shared.get()) };
        assert!(why.contains("could not be deleted"), "{why}");

        let mut d = Downloads::default();
        let done = Arc::new(Shared::new(3));
        done.set(State::Done { path: staged, approved: Arc::new(approved_fixture("m", b"abc")) });
        d.jobs.insert("m".into(), done);
        assert!(d.discard("m"));
        assert!(matches!(d.snapshot().as_slice(), [(_, State::Failed(_))]), "the job stays, with the reason");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A model being installed holds its staged file by path: starting it again must not make a job that could delete it.
    #[test]
    fn a_model_being_installed_is_not_started_again() {
        let dir = scratch("installing");
        let approved = approved_fixture("test-model", b"abc");
        let file = dir.join(&approved.spec.file_name);
        std::fs::write(&file, b"abc").unwrap();
        let activity = crate::activity::Activity::default();
        let mut d = Downloads::default();
        d.set_outcome("test-model", State::Installing);
        assert!(d.start(approved, &dir, &activity).is_err_and(|e| e.contains("installed")));
        assert!(activity.list().is_empty());
        assert!(file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_the_session_stops_a_running_download() {
        let shared = Arc::new(Shared::new(10));
        // a stand-in for the download thread: notices the cancel flag the way the downloader does
        let worker = shared.clone();
        let handle = std::thread::spawn(move || {
            while !worker.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            worker.set(State::Cancelled);
        });
        let mut d = Downloads::default();
        d.jobs.insert("m".into(), shared.clone());
        assert!(d.running());
        let started = web_time::Instant::now();
        drop(d);
        assert!(started.elapsed() < Duration::from_millis(900), "quitting must not wait for a transfer to finish");
        assert_eq!(shared.get(), State::Cancelled);
        handle.join().unwrap();
    }

    #[test]
    fn discarding_a_finished_download_deletes_its_file() {
        let dir = scratch("discard");
        let file = dir.join("staged.onnx");
        std::fs::write(&file, b"x").unwrap();
        let mut d = Downloads::default();
        let shared = Arc::new(Shared::new(1));
        let approved = Arc::new(approved_fixture("m", b"x"));
        shared.set(State::Done { path: file.clone(), approved });
        d.jobs.insert("m".into(), shared);
        assert_eq!(d.snapshot().len(), 1);
        assert!(!d.running());
        assert!(d.discard("m"));
        assert!(!file.exists());
        assert!(d.snapshot().is_empty());
        assert!(!d.discard("m"), "nothing left to discard");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
