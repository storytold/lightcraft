//! Denoise commands (`denoise.*`): the models (list, install, download, test, remove, choose), the settings, and the
//! work (queue, cancel, status, pump, clear). The machinery they drive is [`crate::denoise`].
//!
//! Models live in the folder the host provides (`Session::denoise.models_dir`): one subfolder per model with
//! `model.onnx` (`model.ckpt` for a checkpoint), `denoise-model.json` (its manifest) and `installed.json` (what the user accepted and the file's hash),
//! plus `settings.json` beside them. Model files, archives and manifests are hostile input: sizes are capped, ids are
//! validated before they become folder names, and nothing outside a model's own folder is ever touched.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use lightcraft_catalog::PhotoId;
use lightcraft_denoise::archive;
use lightcraft_denoise::hash::{sha256_file, sha256_reader};
use lightcraft_denoise::known;
use lightcraft_denoise::manifest::{self, DenoiserManifest, MAX_MANIFEST_BYTES, MAX_MODEL_BYTES, ModelFormat};
use lightcraft_develop::DenoiseModelPin;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::denoise::{Pace, RunOn, Settings, forget_gpu_set_ups, installed_models, read_capped, read_settings, write_atomic, write_settings};
use crate::model_download::{ApprovedDownload, State};
use crate::{EngineError, Result, Session};

fn fail(what: &str, e: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("{what}: {e}"))
}

fn models_dir(s: &Session, cmd: &str) -> Result<PathBuf> {
    s.denoise.models_dir.clone().ok_or_else(|| bad(cmd, "this build has nowhere to keep denoise models (the desktop app does)"))
}

/// Remember the pre-upgrade default before a change can replace its settings or weights.
fn model_change_dir(s: &Session, cmd: &str) -> Result<PathBuf> {
    let dir = models_dir(s, cmd)?;
    crate::denoise::ensure_legacy_settings(&dir).map_err(EngineError::Other)?;
    Ok(dir)
}

/// What a command says about a model.
fn row(m: &DenoiserManifest, installed: bool, selected: bool, accepted: &Value) -> Value {
    let model = known::find(&m.id);
    let download = model.as_ref().and_then(|k| k.download.as_ref());
    json!({
        "id": m.id,
        "name": m.name,
        "version": m.version,
        "licence": m.licence,
        "provenance": m.provenance,
        "source": m.source,
        "sizeBytes": m.size_bytes,
        "sha256": m.sha256,
        "tile": m.tile,
        "known": model.is_some(),
        "downloadHost": download.map(|d| known::host(&d.url)),
        "downloadSizeBytes": download.map(|d| d.size_bytes),
        "installed": installed,
        "selected": selected,
        "accepted": accepted,
    })
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    s.denoise_refresh_active(true);
    let dir = s.denoise.models_dir.clone();
    let st = dir.as_deref().map(read_settings).unwrap_or_default();
    let installed = dir.as_deref().map(installed_models).unwrap_or_default();
    let on_disk = |id: &str| installed.iter().find(|i| i.manifest.id == id);
    let chosen = |id: &str| st.model.as_deref() == Some(id);
    let mut models: Vec<Value> = Vec::new();
    for k in known::all() {
        let found = on_disk(&k.manifest.id);
        if let Some(i) = found {
            models.push(row(&i.manifest, true, chosen(&i.manifest.id), &i.accepted));
        } else if k.download.is_some() {
            models.push(row(&k.manifest, false, false, &Value::Null));
        }
    }
    for i in installed.iter().filter(|i| known::find(&i.manifest.id).is_none()) {
        models.push(row(&i.manifest, true, chosen(&i.manifest.id), &i.accepted));
    }
    Ok(json!({
        "dir": dir.as_ref().map(|d| d.display().to_string()),
        "productsDir": s.denoise_products_dir().map(|d| d.display().to_string()),
        "model": st.model,
        // whether this build can run denoise models (the `denoise` feature: our pure-Rust CPU/GPU runners)
        "runtime": cfg!(feature = "denoise"),
        "auto": st.auto(),
        "cacheGb": st.cache_bytes() >> 30,
        "threads": st.threads,
        "runOn": st.run_on().name(),
        "models": models,
    }))
}

/// What a file the user pointed at is, as far as installing it goes.
struct Source {
    manifest: DenoiserManifest,
    /// The `.onnx` inside the archive; `None` when the file is the `.onnx`.
    entry: Option<&'static str>,
    file_name: String,
    size_bytes: u64,
    ignored_manifest: bool,
    /// The catalog identity when an ONNX sidecar chooses a different one for the same file.
    catalog_identity: Option<DenoiseModelPin>,
}

fn local_manifest(sibling: &Path, c: &str) -> Result<DenoiserManifest> {
    let bytes = read_capped(sibling, MAX_MANIFEST_BYTES).ok_or_else(|| bad(c, "denoise-model.json could not be read or is too large"))?;
    let manifest = manifest::parse(&bytes).map_err(|e| bad(c, format!("denoise-model.json: {e} (see docs/denoise.md)")))?;
    local_format(&manifest, c)?;
    if manifest.id == lightcraft_denoise::builtin::ID {
        return Err(bad(c, "the id `builtin` is LightCraft's own denoiser: give the model another id in its denoise-model.json"));
    }
    Ok(manifest)
}

fn bind_local_manifest(local: &mut DenoiserManifest, catalog: Option<&DenoiserManifest>, c: &str) -> Result<Option<DenoiseModelPin>> {
    let Some(known) = catalog else {
        return Ok(None);
    };
    // Keep the verified digest through consent and the staged copy, even for a custom identity.
    if local.sha256.is_none() {
        local.sha256 = known.sha256.clone();
    }
    if local.id != known.id || local.version != known.version {
        return Ok(Some(DenoiseModelPin { id: known.id.clone(), version: known.version.clone(), sha256: known.sha256.clone() }));
    }
    // The catalog ID, version and verified weight hash resolve saved edits. Keep their rendering contract.
    if (local.domain, local.tile, local.overlap, local.gain, local.format) != (known.domain, known.tile, known.overlap, known.gain, known.format) {
        return Err(bad(c, "denoise-model.json cannot change the rendering parameters of the same catalog model ID and version"));
    }
    Ok(None)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn identify(path: &Path, c: &str) -> Result<Source> {
    let meta = std::fs::metadata(path).map_err(|e| bad(c, format!("cannot read `{}`: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(bad(c, format!("`{}` is not a file", path.display())));
    }
    if meta.len() == 0 || meta.len() > MAX_MODEL_BYTES {
        return Err(bad(c, "a model file must be between 1 byte and 2 GiB"));
    }
    let size_bytes = meta.len();
    let file_name = file_name(path);
    let onnx = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("onnx"));
    let sibling = path.with_file_name("denoise-model.json");
    let local = (onnx && sibling.is_file()).then(|| local_manifest(&sibling, c));
    let declares_hash = matches!(&local, Some(Ok(manifest)) if manifest.sha256.is_some());
    let hash = (declares_hash || known::matches_known_file_size(size_bytes))
        .then(|| std::fs::File::open(path).and_then(|file| sha256_reader(file.take(size_bytes + 1))))
        .transpose()
        .map_err(|e| fail(&format!("could not read {}", path.display()), e))?;
    let catalog = hash.as_deref().and_then(known::by_sha256);
    // A matching local sidecar can restore an identity already pinned in a photo.
    let mut local_error = None;
    if let Some(local) = local {
        let checked = local.and_then(|mut manifest| {
            if let Some(declared) = manifest.sha256.as_deref()
                && Some(declared) != hash.as_deref()
            {
                return Err(bad(c, "denoise-model.json names a different file (its SHA-256 differs)"));
            }
            let catalog_identity = bind_local_manifest(&mut manifest, catalog.as_ref(), c)?;
            Ok((manifest, catalog_identity))
        });
        match checked {
            Ok((manifest, catalog_identity)) => {
                return Ok(Source { manifest, entry: None, file_name, size_bytes, ignored_manifest: false, catalog_identity });
            }
            Err(error) => local_error = Some(error),
        }
    }
    if let Some(hash) = hash {
        let ignored_manifest = local_error.is_some();
        if let Some(k) = known::by_archive_sha256(&hash) {
            return Ok(Source { manifest: k.manifest, entry: k.entry, file_name, size_bytes, ignored_manifest, catalog_identity: None });
        }
        if let Some(manifest) = catalog {
            return Ok(Source { manifest, entry: None, file_name, size_bytes, ignored_manifest, catalog_identity: None });
        }
    }
    if let Some(error) = local_error {
        return Err(error);
    }
    let why = if !onnx {
        "LightCraft does not know this file. Choose an ONNX file with a denoise-model.json beside it or a recognized model archive (see docs/denoise.md)."
    } else if path.with_file_name("model.json").is_file() {
        "No denoise-model.json beside this .onnx file. The model.json there is another app's description, which LightCraft \
         does not read: it needs its own denoise-model.json (see docs/denoise.md)"
    } else {
        "No denoise-model.json beside this .onnx file: LightCraft needs one that says how to use the model (see docs/denoise.md)"
    };
    Err(bad(c, why))
}

enum InstallSource {
    Local(Option<Box<DenoiserManifest>>),
    Download(Arc<ApprovedDownload>),
}

/// A model chosen as a local file is an ONNX network: its `.onnx` is what the file pickers and `inspect` ask for. Other
/// formats (the nonlocal match-filter checkpoint) come only from the catalog's download, whose file LightCraft knows.
fn local_format(m: &DenoiserManifest, c: &str) -> Result<()> {
    if m.format == ModelFormat::Onnx {
        return Ok(());
    }
    Err(bad(
        c,
        "this denoise-model.json describes a model that is not ONNX: a local model must be an .onnx file. Models in other \
         formats are installed from LightCraft's own list (`denoise.models.download`)",
    ))
}

/// Install the model in `src`. A model that passes its self-test becomes the one in use (`activate`, the default): installing
/// a model is how someone says they want it. `verified` is for a download whose hash was already checked.
struct InstallFile<'a> {
    dir: &'a Path,
    run_on: RunOn,
    accepted_at: String,
    command: &'a str,
    src: &'a Path,
    acknowledged: bool,
    source: &'a InstallSource,
}

fn download_hash(path: &Path, approved: &ApprovedDownload) -> Result<String> {
    let file = std::fs::File::open(path).map_err(|e| fail("could not read the downloaded model", e))?;
    let size = file.metadata().map_err(|e| fail("could not check the downloaded model", e))?.len();
    if size != approved.spec.size_bytes {
        return Err(EngineError::Other("the downloaded model no longer matches its approved size".into()));
    }
    let hash = sha256_reader(file.take(size + 1)).map_err(|e| fail("could not check the downloaded model", e))?;
    if hash != approved.spec.sha256 {
        return Err(EngineError::Other("the downloaded model no longer matches its approved SHA-256".into()));
    }
    Ok(hash)
}

fn install_file(loader: &crate::denoise::Loader, request: InstallFile<'_>) -> Result<(Value, Arc<dyn crate::denoise::Model>)> {
    let InstallFile { dir, run_on, accepted_at, command: c, src, acknowledged, source } = request;
    let (m, entry, download) = match source {
        InstallSource::Local(inspected) => {
            let ident = identify(src, c)?;
            if inspected.as_deref().is_some_and(|shown| shown != &ident.manifest) {
                return Err(bad(c, "the model description changed after inspection; reopen the file to review its terms"));
            }
            (ident.manifest, ident.entry, None)
        }
        InstallSource::Download(approved) => (approved.manifest.clone(), approved.entry, Some(approved.as_ref())),
    };
    manifest::validate(&m).map_err(|e| bad(c, e.to_string()))?;
    if !acknowledged {
        return Err(bad(
            c,
            "the licence has not been accepted: show the user its terms (see `denoise.models.list`) and pass `acknowledged: true` once they agree",
        ));
    }
    let home = dir.join(&m.id);
    let file = m.format.file_name();
    // one installation of an id at a time, in every process sharing this folder: held from the check below through the
    // clean-up, which is dropped first, so a failed installation never deletes the files of one that finished meanwhile
    let _lock = InstallLock::take(dir, &m.id).map_err(|e| bad(c, e))?;
    // an id is taken whatever its format: a folder never holds two models, and the clean-up below never meets another's
    if occupied(&home) {
        return Err(bad(c, "that model is already installed; remove it before installing a replacement"));
    }
    std::fs::create_dir_all(&home).map_err(|e| fail("could not create the model's folder", e))?;
    let mut cleanup = InstallCleanup { home: home.clone(), armed: true };
    let (part, final_path) = (home.join(format!("{file}.part")), home.join(file));
    let _ = std::fs::remove_file(&part);
    let placed: Result<()> = match entry {
        Some(entry) => {
            if let Some(approved) = download {
                download_hash(src, approved)?;
            }
            archive::extract(src, entry, &part, MAX_MODEL_BYTES).map(|_| ()).map_err(|e| fail("could not take the model out of the archive", e))
        }
        None if download.is_some() && std::fs::rename(src, &part).is_ok() => Ok(()),
        None => std::fs::copy(src, &part).map(|_| ()).map_err(|e| fail("could not copy the model (is the disk full?)", e)),
    };
    placed?;
    let sha256 = match (entry, download) {
        (None, Some(approved)) => download_hash(&part, approved),
        _ => sha256_file(&part).map_err(|e| fail("could not check the model", e)),
    }?;
    if m.sha256.as_ref().is_some_and(|want| *want != sha256) {
        return Err(EngineError::Other("the model file is not the one its description names (its SHA-256 differs)".into()));
    }
    // Test the staged file first. A failed replacement preserves the installed model.
    let model = loader(&part, &m).map_err(|e| bad(c, e))?;
    let test = match model.self_test(run_on) {
        Ok(t) => t,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(bad(c, e));
        }
    };
    // An installed id is immutable: installing again must never destroy a usable model.
    if occupied(&home) {
        // another installation finished first: its files are not this one's to clean up
        cleanup.armed = false;
        let _ = std::fs::remove_file(&part);
        return Err(bad(c, "that model is already installed; remove it before installing a replacement"));
    }
    std::fs::rename(&part, &final_path).map_err(|e| fail("could not finish the copy", e))?;
    write_atomic(&home.join("denoise-model.json"), &serde_json::to_vec_pretty(&m).map_err(|e| fail("manifest", e))?).map_err(EngineError::Other)?;
    let accepted = json!({
        "acceptedAt": accepted_at,
        "licence": m.licence.name,
        "commercial": m.licence.commercial,
        "fileName": file_name(src),
        "sha256": sha256,
        "selfTest": test,
    });
    write_atomic(&home.join("installed.json"), &serde_json::to_vec_pretty(&accepted).map_err(|e| fail("record", e))?).map_err(EngineError::Other)?;
    cleanup.armed = false;
    Ok((json!({"installed": row(&m, true, false, &accepted), "model": m.id}), model))
}

/// Whether a model of any format is installed in `home`.
fn occupied(home: &Path) -> bool {
    [ModelFormat::Onnx, ModelFormat::NonlocalMatchFilter].iter().any(|f| home.join(f.file_name()).exists())
}

/// Held while one installation of a model id runs, across sessions and processes: an exclusive operating-system lock
/// (`File::try_lock`) on `.<id>.installing` beside the model's folder, as `lensfun_download`'s `DirLock` does. The
/// system lets go of it when the file closes, however the process ends; the empty file stays, so that a second process
/// never locks a new file of the same name while the first still holds the old one.
struct InstallLock {
    file: std::fs::File,
}

impl InstallLock {
    fn take(dir: &Path, id: &str) -> std::result::Result<InstallLock, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        let path = dir.join(format!(".{id}.installing"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(InstallLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => Err("that model is being installed (in another LightCraft window)".into()),
            Err(std::fs::TryLockError::Error(e)) => Err(format!("could not lock {}: {e}", path.display())),
        }
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Removes only files created for this new installation, including on a worker panic.
struct InstallCleanup {
    home: PathBuf,
    armed: bool,
}
impl Drop for InstallCleanup {
    fn drop(&mut self) {
        if self.armed {
            for name in ["model.onnx.part", "model.onnx", "model.ckpt.part", "model.ckpt", "denoise-model.json", "installed.json"] {
                let _ = std::fs::remove_file(self.home.join(name));
            }
            let _ = std::fs::remove_dir(&self.home);
        }
    }
}

enum InstallActivation {
    Explicit(bool),
    IfUnset,
}

pub(crate) struct InstallJob {
    id: String,
    activation: InstallActivation,
    result: mpsc::Receiver<std::result::Result<(Value, Arc<dyn crate::denoise::Model>), String>>,
}

fn activate_install(s: &mut Session, result: &Value, model: Arc<dyn crate::denoise::Model>, activation: InstallActivation) -> Result<Value> {
    let dir = models_dir(s, "denoise.models.install")?;
    let id = result["installed"]["id"].as_str().ok_or_else(|| bad("denoise.models.install", "missing installed id"))?;
    let mut st = read_settings(&dir);
    let activate = match activation {
        InstallActivation::Explicit(activate) => activate,
        InstallActivation::IfUnset => st.model.is_none(),
    };
    if activate {
        st.model = Some(id.to_string());
        write_settings(&dir, &st).map_err(EngineError::Other)?;
    }
    s.denoise.touch();
    s.denoise_refresh_active(true);
    s.denoise_keep_model(id, model);
    let mut v = result.clone();
    v["installed"]["selected"] = json!(st.model.as_deref() == Some(id));
    v["model"] = json!(st.model);
    Ok(v)
}

fn start_install(s: &mut Session, src: PathBuf, id: String, activation: InstallActivation, source: InstallSource) -> Result<Value> {
    const C: &str = "denoise.models.install";
    if s.denoise.install.is_some() {
        return Err(bad(C, "another model is being installed"));
    }
    let dir = model_change_dir(s, C)?;
    let loader = s.denoise.loader.clone();
    let run_on = s.denoise.settings.run_on();
    let at = (s.clock)();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("denoise-model-install".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _held = crate::memory::work_gate().acquire(512 * 1024 * 1024);
                install_file(&loader, InstallFile { dir: &dir, run_on, accepted_at: at, command: C, src: &src, acknowledged: true, source: &source })
                    .map_err(|e| plain(&e))
            }))
            .unwrap_or_else(|_| Err("the model installation stopped unexpectedly".into()));
            if matches!(source, InstallSource::Download(_)) {
                let _ = std::fs::remove_file(&src);
            }
            let _ = tx.send(outcome);
        })
        .map_err(|e| bad(C, format!("could not start installation: {e}")))?;
    s.denoise.install = Some(InstallJob { id: id.clone(), activation, result: rx });
    s.denoise.downloads.set_outcome(&id, State::Installing);
    Ok(json!({"started": id}))
}

fn install(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.install";
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let acknowledged = bool_or(p, "acknowledged", false);
    let activate = bool_or(p, "activate", true);
    if !acknowledged {
        return Err(bad(C, "the licence has not been accepted: show its terms first"));
    }
    let inspected_model = p
        .get("inspectedModel")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()).map_err(|e| bad(C, format!("invalid inspected model: {e}"))))
        .transpose()?;
    let source = InstallSource::Local(inspected_model);
    if bool_or(p, "background", false) {
        return start_install(s, PathBuf::from(path), "local-install".into(), InstallActivation::Explicit(activate), source);
    }
    if s.denoise.install.is_some() {
        return Err(bad(C, "another model is being installed"));
    }
    let (result, model) = install_file(
        &s.denoise.loader,
        InstallFile {
            dir: &model_change_dir(s, C)?,
            run_on: s.denoise.settings.run_on(),
            accepted_at: (s.clock)(),
            command: C,
            src: Path::new(path),
            acknowledged,
            source: &source,
        },
    )?;
    activate_install(s, &result, model, InstallActivation::Explicit(activate))
}

/// Identify the model and its terms without extracting or executing it.
fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_param(p, "path").ok_or_else(|| bad("denoise.models.inspect", "missing `path`"))?;
    s.denoise_inspect_job(path.to_string())()
}

impl Session {
    /// Whether installing model `id` would be refused because its folder already holds a model file (the installer's own check).
    pub fn denoise_model_present(&self, id: &str) -> bool {
        models_dir(self, "denoise.models.inspect").is_ok_and(|d| occupied(&d.join(id)))
    }

    /// `denoise.models.inspect` for the file at `path`, to run on any thread: it may hash the whole file (up to 2 GiB).
    pub fn denoise_inspect_job(&self, path: String) -> impl FnOnce() -> Result<Value> + Send + use<> {
        const C: &str = "denoise.models.inspect";
        let dir = models_dir(self, C);
        move || {
            let source = identify(Path::new(&path), C)?;
            let dir = dir?;
            Ok(json!({
                "kind": "model", "domain": "denoise", "path": path, "fileName": source.file_name,
                "sizeBytes": source.size_bytes, "ignoredManifest": source.ignored_manifest, "alreadyInstalled": occupied(&dir.join(&source.manifest.id)),
                "model": source.manifest, "catalogIdentity": source.catalog_identity,
            }))
        }
    }
}

/// What an error says, without the command it came from (for a line shown to the user).
fn plain(e: &EngineError) -> String {
    match e {
        EngineError::BadParams { msg, .. } => msg.clone(),
        other => other.to_string(),
    }
}

/// Install accepted downloads and choose the first downloaded model if no default was set.
/// Called by `denoise.models.downloads` and by every frame's `denoise.pump`.
pub(crate) fn finish_downloads(s: &mut Session) {
    if let Some(job) = &s.denoise.install {
        let outcome = match job.result.try_recv() {
            Ok(v) => Some(v),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("the installation worker stopped".into())),
        };
        if let Some(outcome) = outcome
            && let Some(job) = s.denoise.install.take()
        {
            let state = match outcome {
                Ok((v, model)) => match activate_install(s, &v, model, job.activation) {
                    Ok(_) => State::Installed,
                    Err(e) => State::Failed(plain(&e)),
                },
                Err(e) => State::Failed(e),
            };
            s.denoise.downloads.set_outcome(&job.id, state);
        }
    }
    if s.denoise.install.is_none()
        && let Some((id, path, approved)) = s.denoise.downloads.finished().into_iter().next()
    {
        let result = if id == approved.spec.id && id == approved.manifest.id {
            start_install(s, path, id.clone(), InstallActivation::IfUnset, InstallSource::Download(approved))
        } else {
            Err(bad("denoise.models.download", "the downloaded model does not match the approved model ID"))
        };
        if let Err(e) = result {
            s.denoise.downloads.set_outcome(&id, State::Failed(plain(&e)));
        }
    }
}

fn download(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.download";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let dir = models_dir(s, C)?;
    let k = known::find(id).ok_or_else(|| bad(C, "LightCraft has no download for that model: get the file from its page, then add it"))?;
    let spec = k.download.clone().ok_or_else(|| bad(C, "LightCraft has no download for that model: get the file from its page, then add it"))?;
    if !cfg!(feature = "denoise") {
        return Err(bad(C, "this build cannot run denoise models, so there is nothing to download for it"));
    }
    if !bool_or(p, "acknowledged", false) {
        return Err(bad(
            C,
            "the licence has not been accepted: show the user the model's terms (see `denoise.models.list`) and pass `acknowledged: true` once they agree",
        ));
    }
    if installed_models(&dir).iter().any(|i| i.manifest.id == spec.id) {
        return Err(bad(C, "that model is already installed"));
    }
    let host = known::host(&spec.url).to_string();
    let approved = ApprovedDownload { spec, manifest: k.manifest, entry: k.entry };
    s.denoise.downloads.start(approved, &dir, &s.activity).map_err(|e| bad(C, e))?;
    Ok(json!({"started": id, "from": host}))
}

fn download_row(id: &str, state: &State) -> Value {
    let download = known::find(id).and_then(|k| k.download);
    let from = download.as_ref().map(|d| known::host(&d.url));
    match state {
        State::Running { bytes, total } => json!({"id": id, "state": "running", "bytes": bytes, "total": total, "from": from}),
        State::Done { path, .. } => json!({"id": id, "state": "done", "path": path.display().to_string(), "from": from}),
        State::Installing => json!({"id": id, "state": "installing", "from": from}),
        State::Installed => json!({"id": id, "state": "installed", "from": from}),
        State::Failed(why) => json!({"id": id, "state": "failed", "error": why, "from": from}),
        State::Cancelled => json!({"id": id, "state": "cancelled", "from": from}),
    }
}

fn downloads(s: &mut Session, _: &Value) -> Result<Value> {
    finish_downloads(s);
    let all: Vec<Value> = s.denoise.downloads.snapshot().iter().map(|(id, st)| download_row(id, st)).collect();
    Ok(json!({"running": s.denoise.downloads.running(), "downloads": all}))
}

fn download_cancel(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.downloadCancel";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    Ok(json!({"discarded": s.denoise.downloads.discard(id)}))
}

fn test(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.test";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let dir = models_dir(s, C)?;
    let found = installed_models(&dir).into_iter().find(|i| i.manifest.id == id).ok_or_else(|| bad(C, "that model is not installed"))?;
    let run_on = s.denoise.settings.run_on();
    let result = (s.denoise.loader)(&found.onnx, &found.manifest).and_then(|m| m.self_test(run_on));
    let (ok, detail) = match &result {
        Ok(v) => (true, v.clone()),
        Err(e) => (false, json!(e)),
    };
    // keep the latest outcome with the model's record
    let mut record = found.accepted;
    if let Some(o) = record.as_object_mut() {
        o.insert("selfTest".into(), if ok { detail.clone() } else { json!({"ok": false, "error": detail}) });
        write_atomic(&found.onnx.with_file_name("installed.json"), &serde_json::to_vec_pretty(&record).map_err(|e| fail("record", e))?)
            .map_err(EngineError::Other)?;
    }
    Ok(json!({"id": id, "ok": ok, "result": detail}))
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.remove";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let dir = model_change_dir(s, C)?;
    if !lightcraft_denoise::licence::valid_id(id) {
        return Err(bad(C, "not a model id"));
    }
    let home = dir.join(id);
    // only a folder that is a model (it has a manifest) is ever deleted
    if !home.join("denoise-model.json").is_file() {
        return Err(bad(C, "that model is not installed"));
    }
    std::fs::remove_dir_all(&home).map_err(|e| fail("could not remove the model", e))?;
    let mut st = read_settings(&dir);
    if st.model.as_deref() == Some(id) {
        st.model = installed_models(&dir).into_iter().map(|i| i.manifest.id).find(|m| m != id);
        write_settings(&dir, &st).map_err(EngineError::Other)?;
    }
    s.denoise.touch();
    s.denoise_refresh_active(true);
    Ok(json!({"removed": id, "model": st.model}))
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.models.select";
    let dir = model_change_dir(s, C)?;
    let id = match p.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| bad(C, "`id` must be a model id or null"))?.to_string()),
    };
    if let Some(id) = &id
        && !installed_models(&dir).iter().any(|i| &i.manifest.id == id)
    {
        return Err(bad(C, "that denoise model is not installed"));
    }
    let mut st = read_settings(&dir);
    st.model = id;
    write_settings(&dir, &st).map_err(EngineError::Other)?;
    s.denoise.touch();
    s.denoise_refresh_active(true);
    Ok(json!({"model": st.model}))
}

fn settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.settings";
    let dir = models_dir(s, C)?;
    let mut st: Settings = read_settings(&dir);
    if let Some(v) = p.get("auto") {
        st.auto = Some(v.as_bool().ok_or_else(|| bad(C, "`auto` must be true or false"))?);
    }
    if let Some(v) = p.get("cacheGb") {
        let n =
            v.as_u64().filter(|n| (1..=10_000).contains(n)).ok_or_else(|| bad(C, "`cacheGb` must be a whole number of gigabytes from 1 to 10000"))?;
        st.cache_gb = Some(n as u32);
    }
    if let Some(v) = p.get("threads") {
        st.threads = match v {
            Value::Null => None,
            v => Some(v.as_u64().filter(|n| (1..=64).contains(n)).ok_or_else(|| bad(C, "`threads` must be from 1 to 64, or null"))? as u32),
        };
    }
    let run_on = match p.get("runOn") {
        None => None,
        Some(v) => Some(v.as_str().and_then(RunOn::parse).ok_or_else(|| bad(C, "`runOn` must be auto, gpu or cpu"))?),
    };
    if let Some(r) = run_on {
        st.run_on = Some(r.name().to_string());
        st.gpu = None;
    }
    write_settings(&dir, &st).map_err(EngineError::Other)?;
    if run_on.is_some() {
        // a choice of where denoise runs is also a go-ahead to try the card again: a set-up that crashed or gave up
        // before is forgotten, and the loaded model sets the card up afresh for the next photo
        forget_gpu_set_ups(&dir);
        s.denoise_forget_loaded_models();
    }
    s.denoise.touch();
    s.denoise_refresh_active(true);
    // a smaller limit takes effect now
    s.denoise_evict(None);
    Ok(json!({"auto": st.auto(), "cacheGb": st.cache_bytes() >> 30, "threads": st.threads, "runOn": st.run_on().name()}))
}

fn status_json(s: &Session, photo: Option<PhotoId>) -> Value {
    let (files, bytes) = s.denoise_cache_usage();
    let st = &s.denoise.settings;
    let model = s.denoise.active.as_ref().map(|a| json!({"id": a.id, "name": a.manifest.name}));
    let mut v = json!({
        "enabled": s.denoise.active.is_some(),
        "model": model,
        "runtime": cfg!(feature = "denoise"),
        "productsDir": s.denoise_products_dir().map(|d| d.display().to_string()),
        "queued": s.denoise.queued(),
        "running": s.denoise_running_json(),
        "ready": s.media.denoise.len(),
        "made": s.denoise_made(),
        "auto": st.auto(),
        "runOn": st.run_on().name(),
        "device": s.denoise_device(),
        "cache": {"files": files, "bytes": bytes, "limitBytes": st.cache_bytes()},
        "generation": s.denoise.generation,
    });
    if let (Some(id), Some(o)) = (photo, v.as_object_mut()) {
        o.insert("photo".into(), serde_json::to_value(s.denoise_photo_state(id)).unwrap_or(Value::Null));
    }
    v
}

fn target_photo(s: &Session, p: &Value, command: &str) -> Result<PhotoId> {
    super::photo_id(p, command)?.or_else(|| s.active()).ok_or_else(|| bad(command, "select a raw photo"))
}

fn photo_info(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.photo.info";
    let id = target_photo(s, p, C)?;
    s.denoise_refresh_active(false);
    let settings = s.develop_of(id).ok_or_else(|| bad(C, "no such photo"))?;
    let saved = settings.enhance.denoise_model.as_ref();
    let pin = saved.cloned().unwrap_or_else(|| s.denoise_assignment_pin());
    let manifests = s.denoise_manifests();
    let name = manifests.iter().find(|m| m.id == pin.id).map_or(pin.id.as_str(), |m| m.name.as_str());
    let models: Vec<_> = manifests.iter().map(|m| json!({"id": m.id, "name": m.name, "version": m.version, "available": true})).collect();
    Ok(json!({
        "id": id.0, "assigned": saved.is_some(), "models": models,
        "model": {"id": pin.id, "name": name, "version": pin.version, "sha256": pin.sha256, "available": s.denoise_validate_pin(&pin)}
    }))
}

fn photo_model(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.photo.model";
    let id = target_photo(s, p, C)?;
    let model = str_param(p, "model").ok_or_else(|| bad(C, "missing `model`"))?;
    s.denoise_refresh_active(true);
    let pin = s.denoise_pin(model).map_err(EngineError::Other)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?;
    if !crate::denoise::eligible(photo) {
        return Err(bad(C, "AI Denoise applies to raw photos developed from their sensor data"));
    }
    if photo.develop.enhance.denoise_model.as_ref() != Some(&pin) {
        s.end_interaction_on(id)?;
        let mut settings = (*s.develop_of(id).ok_or_else(|| bad(C, "no such photo"))?).clone();
        settings.enhance.denoise_model = Some(pin);
        let op = s.develop_op(id, settings, "Denoise Model").ok_or_else(|| bad(C, "no such photo"))?;
        s.commit("Denoise Model", op)?;
    }
    photo_info(s, &json!({"id": id.0}))
}

/// The Amount a photo starts at when Denoise is first switched on.
fn first_amount(photo: &lightcraft_catalog::Photo) -> f64 {
    if xtrans_body(&photo.meta.make, &photo.meta.camera) { 70.0 } else { 50.0 }
}

/// Whether a camera is a Fujifilm X body with an X-Trans sensor, by name: only the starting Amount depends on it, so the
/// file need not be opened. (The X-A bodies, X-T100, X-T200, XF10, GFX and the first X100 have Bayer sensors, the X10 and
/// X-S1 EXR ones.)
fn xtrans_body(make: &str, camera: &str) -> bool {
    let name = camera.to_ascii_uppercase();
    let model = name.strip_prefix("FUJIFILM").unwrap_or(&name).trim();
    let fuji = name.starts_with("FUJIFILM") || make.to_ascii_uppercase().contains("FUJI");
    let other = matches!(model, "X100" | "X-S1" | "X-T100" | "X-T200") || model.starts_with("X-A");
    fuji && !other && ["X-", "X100", "X70", "X20", "X30", "XQ1", "XQ2"].iter().any(|m| model.starts_with(m))
}

/// A per-photo switch, independent of the selection and Auto Sync. On first use, Amount defaults to 50%, or 70% on Fujifilm X-Trans bodies.
fn toggle(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.toggle";
    let id = target_photo(s, p, C)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?;
    if !crate::denoise::eligible(photo) {
        return Err(bad(C, "AI Denoise applies to raw photos developed from their sensor data"));
    }
    let first = first_amount(photo);
    let mut d = (*s.develop_of(id).ok_or_else(|| bad(C, "no such photo"))?).clone();
    let on = match p.get("enabled") {
        Some(v) => v.as_bool().ok_or_else(|| bad(C, "`enabled` must be true or false"))?,
        None => !d.enhance.denoise_enabled(),
    };
    let assign = on && d.enhance.denoise_model.is_none();
    if on {
        if !d.enhance.denoise.is_finite() {
            return Err(bad(C, "the photo has an invalid Denoise amount"));
        }
        s.denoise_refresh_active(true);
        if assign {
            d.enhance.denoise_model = Some(s.denoise_assignment_pin());
        }
        s.denoise_validate_settings(&d).map_err(EngineError::Other)?;
    }
    // The switch is its own setting: the Amount stays where it is (0 included) when it is flipped, so flipping compares
    // with and without. A photo that never had an Amount starts at 50 the first time,
    // one from an X-Trans body at 70 (the strength its filter was judged best at).
    let amount = if on && d.enhance.denoise_on.is_none() && d.enhance.denoise <= 0.0 { first } else { d.enhance.denoise };
    if assign || d.enhance.denoise != amount || d.enhance.denoise_on != Some(on) {
        s.end_interaction_on(id)?;
        let mut settings = (*s.develop_of(id).ok_or_else(|| bad(C, "no such photo"))?).clone();
        if assign {
            settings.enhance.denoise_model = d.enhance.denoise_model;
        }
        settings.enhance.denoise = amount;
        settings.enhance.denoise_on = Some(on);
        let op = s.develop_op(id, settings, "AI Denoise").ok_or_else(|| bad(C, "no such photo"))?;
        s.commit("AI Denoise", op)?;
    }
    if on {
        s.denoise_enqueue(&[id], true, false);
    } else {
        s.denoise_cancel(Some(id), false);
    }
    Ok(json!({"id": id.0, "enabled": on, "amount": amount}))
}

fn queue(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "denoise.queue";
    s.denoise_refresh_active(true);
    if s.denoise.active.is_none() {
        return Err(bad(C, "no denoise model is chosen: install one first (`denoise.models.download` or `denoise.models.install`)"));
    }
    if s.denoise_products_dir().is_none() {
        return Err(bad(C, "denoise keeps its pictures in the library's folder: open a library on disk first"));
    }
    let ids = match super::photo_ids(p, C)? {
        Some(ids) => ids,
        None => match str_param(p, "scope").unwrap_or("selected") {
            "selected" => s.selection.active.iter().chain(s.selection.ids.iter()).copied().collect(),
            "visible" => s.visible_cloned().to_vec(),
            "withAmount" => s.catalog.photos().filter(|ph| ph.develop.denoise_amount() > 0.0).map(|ph| ph.id).collect(),
            other => return Err(bad(C, format!("unknown scope `{other}`: use selected, visible or withAmount"))),
        },
    };
    let queued = s.denoise_enqueue(&ids, false, bool_or(p, "retry", false));
    let mut v = status_json(s, None);
    if let Some(o) = v.as_object_mut() {
        o.insert("added".into(), json!(queued));
    }
    Ok(v)
}

fn cancel(s: &mut Session, p: &Value) -> Result<Value> {
    let photo = super::photo_id(p, "denoise.cancel")?;
    let n = s.denoise_cancel(photo, bool_or(p, "all", photo.is_none()));
    Ok(json!({"cancelled": n}))
}

fn status(s: &mut Session, p: &Value) -> Result<Value> {
    s.denoise_refresh_active(false);
    Ok(status_json(s, super::photo_id(p, "denoise.status")?))
}

/// `denoise.pump {pace?}`: cheap to call every frame. Takes in what the background job has finished and keeps one going.
fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    s.denoise_pump(Pace::parse(p.get("pace").and_then(Value::as_str)));
    s.denoise_track();
    Ok(json!({
        "active": s.denoise.active.is_some(),
        "running": s.denoise_running_json(),
        "queued": s.denoise.queued(),
        "ready": s.media.denoise.len(),
        "generation": s.denoise.generation,
        "downloading": s.denoise.downloads.running(),
    }))
}

fn clear(s: &mut Session, _: &Value) -> Result<Value> {
    let (files, bytes) = s.denoise_clear();
    Ok(json!({"deleted": files, "bytes": bytes}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "denoise.photo.info", "Photo Denoise Model", [], None, "{id?} → the assigned or default denoiser and available models", always, photo_info),
        cmd!(
            "denoise.photo.model",
            "Choose Photo Denoise Model",
            [],
            None,
            "{id?, model} → remember an installed denoiser or builtin for this raw photo",
            always,
            photo_model
        ),
        cmd!(query "denoise.models.list", "Denoise Models", [], None, "{} → {dir, productsDir, model, runtime, auto, cacheGb, threads, runOn, models: [{id, name, version, licence{name, commercial, url, notice}, provenance, source, sizeBytes, sha256, tile, known, downloadHost, downloadSizeBytes, installed, selected, accepted}]} — `sizeBytes` is the ONNX model size. `downloadSizeBytes` is the transfer size, or null when there is no pinned download", always, list),
        cmd!(query "denoise.models.inspect", "Inspect Denoise Model", [], None, "{path} → model terms from the catalog or an adjacent manifest; never executes the file", always, inspect),
        cmd!(query "denoise.models.install", "Install Denoise Model", [], None, "{path, acknowledged: true, activate?: true, background?: false, inspectedModel?: manifest} → {installed, model} or {started} — install a denoise model from a file: an .onnx with a denoise-model.json beside it, or an archive LightCraft knows (the darktable `.dtmodel`). `acknowledged` must be true: the user has been shown the model's licence and accepted it. Pass the manifest from inspect as `inspectedModel` to reject a changed description. Unless `activate` is false it becomes the default for new denoise edits", always, install),
        cmd!(query "denoise.models.download", "Download Denoise Model", [], None, "{id, acknowledged: true} → {started, from} — fetch a model LightCraft has a pinned address for (see `downloadHost` in the list) in the background over HTTPS with lightcraft-fetch. `acknowledged` must be true: the user has been shown the model's terms and accepted them. It is checked against its size and SHA-256, installed and chosen if no default model is set; `denoise.models.downloads` shows how far it is", always, download),
        cmd!(query "denoise.models.downloads", "Denoise Model Downloads", [], None, "{} → {running, downloads: [{id, state: running | done | installed | failed | cancelled, bytes, total, error, from}]} — also installs any download that has arrived", always, downloads),
        cmd!(query "denoise.models.downloadCancel", "Cancel Denoise Model Download", [], None, "{id} → {discarded} — stop a download, or delete a finished one that was not installed", always, download_cancel),
        cmd!(query "denoise.models.test", "Test Denoise Model", [], None, "{id} → {ok, result} — load an installed model and check it gives sensible pictures; needs the denoise runtime", always, test),
        cmd!(query "denoise.models.remove", "Remove Denoise Model", [], None, "{id} → {removed, model} — delete an installed model (its cached pictures stay until they are evicted)", always, remove),
        cmd!(query "denoise.models.select", "Choose Denoise Model", [], None, "{id: installed model | null} → {model} — choose the default for new denoise edits; null uses the built-in denoiser", always, select),
        cmd!(query "denoise.settings", "Denoise Settings", [], None, "{auto?: bool, cacheGb?: 1..10000, threads?: 1..64 | null, runOn?: auto | gpu | cpu} → the settings — `auto`: make the picture of the photos being looked at that have a Denoise amount; `cacheGb`: how much the cached pictures may take; `threads`: most tiles run at once; `runOn`: where the model runs — `auto` (the default) the graphics card where it is faster than the processor (both timed on this computer when the card is set up), `gpu` the card whenever it can run the model, `cpu` the processor. X-Trans photos always use the processor. Setting `runOn` also lets the card be tried again after a set-up that failed or closed LightCraft", always, settings),
        cmd!(
            "denoise.toggle",
            "AI Denoise",
            [],
            None,
            "{id?: photoId, enabled?: bool} → {id, enabled, amount} — turn AI Denoise on (initially at 50%, or 70% for a Fujifilm X-Trans camera) or off for one raw photo, independent of selection and Auto Sync; remembers the current default on first use",
            always,
            toggle
        ),
        cmd!(query "denoise.queue", "Denoise Photos", [], None, "{ids?: [photoId], scope?: selected | visible | withAmount, retry?: false} → {added, …status} — make the denoised pictures of raw photos that have none, in the background. `retry` tries photos that failed before", always, queue),
        cmd!(query "denoise.cancel", "Cancel Denoise", [], None, "{id?, all?} → {cancelled} — stop the photo being made and/or forget the ones waiting (all of them when `id` is omitted)", always, cancel),
        cmd!(query "denoise.status", "Denoise Status", [], None, "{id?} → {enabled, model, runtime, productsDir, queued, running: {photo, done, total, seconds} | null, ready, made, auto, runOn, device: {kind: gpu | cpu | pending | none, adapter?, reason?, cardMs?, cpuMs?, fellBack?, remote?: {address, state: pending | unavailable | used | idle | slower | given up, device?, remoteMs?, localMs?, reason?, failures?, lastError?}}, cache: {files, bytes, limitBytes}, generation, photo?: {state: notApplicable | ready | queued | running | failed | idle, …}} — `device` reports the processor during an X-Trans job, independent of the `runOn` preference", always, status),
        cmd!(query "denoise.pump", "Denoise Pump", [], None, "{pace?: pause | light | normal | full} → {active, running, queued, ready, generation, downloading} — called every frame by the app: takes in finished work and keeps one photo going", always, pump),
        cmd!(query "denoise.clear", "Clear Denoise Cache", [], None, "{} → {deleted, bytes} — delete every cached denoised picture of this library (they are made again when wanted)", always, clear),
    ]
}

#[cfg(all(test, feature = "rawnind-model"))]
#[test]
fn a_catalog_identity_keeps_the_original_rendering_parameters() {
    let catalog = known::find("rawnind-bayer").unwrap().manifest;
    let mut local = catalog.clone();
    local.name = "My model label".into();
    assert!(bind_local_manifest(&mut local, Some(&catalog), "inspect").unwrap().is_none());

    local.overlap += 16;
    assert!(bind_local_manifest(&mut local, Some(&catalog), "inspect").is_err());

    local.id = "custom-overlap".into();
    let restore = bind_local_manifest(&mut local, Some(&catalog), "inspect").unwrap().unwrap();
    assert_eq!((restore.id, restore.version, restore.sha256), (catalog.id, catalog.version, catalog.sha256));
}

#[cfg(all(test, feature = "rawnind-model"))]
#[test]
fn a_sidecar_without_a_checksum_keeps_the_recognized_onnx_digest() {
    let catalog = known::find("rawnind-bayer").unwrap().manifest;
    for id in [catalog.id.as_str(), "custom-id"] {
        let mut local = DenoiserManifest { id: id.into(), sha256: None, ..catalog.clone() };
        bind_local_manifest(&mut local, Some(&catalog), "inspect").unwrap();
        assert_eq!(local.id, id);
        assert_eq!(local.sha256, catalog.sha256);
    }
}

#[cfg(test)]
mod xtrans_tests {
    #[test]
    fn only_fujifilm_bodies_with_an_x_trans_sensor_start_at_its_amount() {
        for yes in ["FUJIFILM X-T5", "FUJIFILM X100VI", "Fujifilm X-Pro2", "FUJIFILM X-S10", "FUJIFILM XQ1"] {
            assert!(super::xtrans_body("FUJIFILM", yes), "{yes}");
        }
        for no in ["FUJIFILM X-A7", "FUJIFILM X-T200", "FUJIFILM GFX100S", "FUJIFILM X100", "FUJIFILM XF10"] {
            assert!(!super::xtrans_body("FUJIFILM", no), "{no}");
        }
        assert!(!super::xtrans_body("HASSELBLAD", "Hasselblad X-1D"));
    }
}
