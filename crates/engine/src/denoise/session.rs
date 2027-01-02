#[cfg(feature = "denoise")]
use super::builtin::{builtin_card, builtin_marker};
#[cfg(doc)]
use super::model::Model;
use super::model::STACK;
use super::products::{
    Active, JobSpec, MakeError, Progress, eligible, hot_pixel_share, make_product, product_key, product_path, products_in, sensor_mosaic,
};
use super::settings::{DIR, SETTINGS_TTL, builtin_pin, configured_pin, installed_models, read_settings};
use super::state::{AUTO_LOOK, Failure, MAX_QUEUE, Outcome, Pace, PhotoState, Running};
use super::{
    Arc, DenoiseModelPin, DenoiseSpec, DenoiserManifest, DevelopSettings, HashMap, HashSet, MakeProduct, Mutex, Ordering, PairLoader, Path, PathBuf,
    Photo, PhotoId, PoisonError, Selection, Session, Source, Value, json, product,
};

impl Session {
    /// The processor for an X-Trans job, otherwise the active model's device (see [`Model::device`]).
    pub(crate) fn denoise_device(&self) -> Value {
        if let Some(running) = &self.denoise.running {
            match running.progress.is_xtrans.get() {
                Some(true) => return json!({"kind": "cpu", "reason": "X-Trans denoising uses the processor"}),
                None => return json!({"kind": "pending", "reason": "Preparing the photo."}),
                Some(false) => {}
            }
        }
        let loaded = self.denoise.active.as_ref().and_then(|a| a.model.lock().unwrap_or_else(PoisonError::into_inner).clone());
        match loaded {
            Some(m) => m.device(self.denoise.settings.run_on()),
            #[cfg(feature = "denoise")]
            None if self.denoise.active.as_ref().is_some_and(|a| a.id == lightcraft_denoise::builtin::ID) => {
                let onnx = self.denoise.active.as_ref().map(|a| a.onnx.clone()).unwrap_or_default();
                builtin_card(&builtin_marker(&onnx)).device(self.denoise.settings.run_on())
            }
            None => json!({"kind": "none"}),
        }
    }

    /// Whether the index of the library's denoised pictures waits to be made again (the library was just opened, or
    /// the model choice or the cache changed): until [`Self::denoise_pump`] makes it, no render counts a photo's
    /// picture, so a render key worked out now is not the one the photo's renders will have.
    pub(crate) fn denoise_index_pending(&self) -> bool {
        self.denoise.dirty
    }

    /// The folder the products of the open library are kept in; `None` without a library on disk.
    pub(crate) fn denoise_products_dir(&self) -> Option<PathBuf> {
        self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(DIR))
    }

    /// Refresh the installed models and the default without disturbing photos that still resolve to the same identity.
    pub(crate) fn denoise_refresh_active(&mut self, force: bool) {
        if !force && self.denoise.active_seen.is_some_and(|t| t.elapsed() < SETTINGS_TTL) {
            return;
        }
        self.denoise.active_seen = Some(web_time::Instant::now());
        let dir = self.denoise.models_dir.as_deref();
        self.denoise.settings = dir.map(read_settings).unwrap_or_default();
        let mut models = std::collections::BTreeMap::new();
        let m = lightcraft_denoise::builtin::manifest();
        let builtin = Active {
            id: m.id.clone(),
            onnx: dir.map(|d| d.join(&m.id)).unwrap_or_default(),
            fingerprint: format!("{}@{}", m.id, m.version),
            manifest: m,
            model: Default::default(),
            file_stamp: None,
        };
        models.insert(builtin.id.clone(), builtin);
        for mut i in dir.map(installed_models).unwrap_or_default() {
            let file_stamp = std::fs::metadata(&i.onnx).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
            let previous =
                self.denoise.registry.get(&i.manifest.id).filter(|a| a.onnx == i.onnx && a.file_stamp == file_stamp && file_stamp.is_some());
            let pin = match i.pin(previous.and_then(|a| a.manifest.sha256.as_deref())) {
                Ok(pin) => pin,
                Err(why) => {
                    log::warn!("could not identify denoiser {}: {why}", i.manifest.id);
                    continue;
                }
            };
            // Identical weights can be applied with different tiling or output scaling.
            let fingerprint = json!([pin, i.manifest.domain, i.manifest.tile, i.manifest.overlap, i.manifest.gain]).to_string();
            i.manifest.sha256 = pin.sha256;
            let model = previous.filter(|a| a.manifest == i.manifest).map(|a| a.model.clone()).unwrap_or_default();
            let a = Active { id: pin.id, manifest: i.manifest, onnx: i.onnx, fingerprint, model, file_stamp };
            models.insert(a.id.clone(), a);
        }
        let default_id = self.denoise.settings.model.as_deref().unwrap_or(lightcraft_denoise::builtin::ID);
        let default = models.get(default_id).or_else(|| models.get(lightcraft_denoise::builtin::ID)).cloned();
        let changed = self.denoise.active.as_ref().map(|a| &a.fingerprint) != default.as_ref().map(|a| &a.fingerprint)
            || models.len() != self.denoise.registry.len()
            || models
                .iter()
                .any(|(id, a)| self.denoise.registry.get(id).is_none_or(|old| old.fingerprint != a.fingerprint || old.file_stamp != a.file_stamp));
        self.denoise.active = default;
        self.denoise.registry = models;
        if changed {
            self.denoise.failed.clear();
            self.denoise_cancel_outdated();
            self.denoise_reindex();
            self.denoise.generation += 1;
        }
    }

    pub(crate) fn denoise_assignment_pin(&self) -> DenoiseModelPin {
        if self.denoise.active_seen.is_some()
            && let Some(active) = &self.denoise.active
        {
            return active.pin();
        }
        let Some(dir) = self.denoise.models_dir.as_deref() else { return builtin_pin() };
        configured_pin(dir, &read_settings(dir)).unwrap_or_else(|_| builtin_pin())
    }

    pub(crate) fn denoise_forget_loaded_models(&self) {
        self.denoise.warm_model.forget();
    }

    pub(crate) fn denoise_keep_model(&self, id: &str, model: Arc<dyn super::Model>) {
        if let Some(a) = self.denoise.registry.get(id) {
            self.denoise.warm_model.keep(&a.model, model);
        }
    }

    pub(crate) fn denoise_manifests(&self) -> Vec<DenoiserManifest> {
        self.denoise.registry.values().map(|a| a.manifest.clone()).collect()
    }

    pub(crate) fn denoise_pin(&self, id: &str) -> Result<DenoiseModelPin, String> {
        self.denoise.registry.get(id).map(Active::pin).ok_or_else(|| format!("denoise model `{id}` is not installed"))
    }

    pub(crate) fn denoise_validate_pin(&self, pin: &DenoiseModelPin) -> bool {
        self.denoise_pinned(pin).is_some()
    }

    fn denoise_pinned(&self, pin: &DenoiseModelPin) -> Option<&Active> {
        self.denoise.registry.get(&pin.id).filter(|a| a.manifest.version == pin.version && a.manifest.sha256 == pin.sha256)
    }

    pub(crate) fn denoise_validate_settings(&self, settings: &DevelopSettings) -> Result<(), String> {
        self.denoise_resolve(settings).map(|_| ())
    }

    /// The hot pixel limit changed: the pictures of photos that remove hot pixels have other names now, so the index is
    /// made again and a job making one under its old name stops (#5650). The index is made here, not at the next pump:
    /// a render asked for before that pump would still get the picture made with the old limit.
    pub(crate) fn denoise_hot_pixel_limit_changed(&mut self) {
        let stopped = self.denoise_cancel_outdated();
        self.denoise_reindex();
        if let Some(id) = stopped {
            // (the index leaves the photo being made to its job, and that job is stopped)
            self.denoise_check_photo(id);
            self.denoise_restart(id);
        }
    }

    /// Stop the running job when the picture it makes is not its photo's any more (the photo's key changed under
    /// it). Returns that photo. A job stopped this way before is still returned when the photo's key is the job's
    /// again: it makes no picture, so the photo has to be made again all the same.
    fn denoise_cancel_outdated(&mut self) -> Option<PhotoId> {
        let r = self.denoise.running.as_ref()?;
        if !r.superseded && self.catalog.photo(r.photo).and_then(|p| self.denoise_spec(p)).is_some_and(|(_, key)| key == r.key) {
            return None;
        }
        let r = self.denoise.running.as_mut()?;
        r.superseded = true;
        r.progress.cancel_now();
        Some(r.photo)
    }

    /// Photo `id` has another denoised picture now. With another model (`model_changed`) it leaves the queue. After a
    /// change of Remove Hot Pixels alone it keeps its place there, and the photo that was being made is made again
    /// first: a picture that was asked for is still made, under its new name.
    pub(crate) fn denoise_photo_changed(&mut self, id: PhotoId, model_changed: bool) {
        let restart = if model_changed {
            self.denoise_cancel(Some(id), false);
            false
        } else {
            self.denoise_cancel_outdated() == Some(id)
        };
        self.media.denoise.remove(id);
        self.media.forget_pixels(id);
        self.denoise.failed.remove(&id);
        self.denoise_check_photo(id);
        if restart {
            self.denoise_restart(id);
        }
        self.denoise.generation += 1;
    }

    fn denoise_resolve(&self, settings: &DevelopSettings) -> Result<&Active, String> {
        let Some(pin) = &settings.enhance.denoise_model else {
            return self.denoise.active.as_ref().ok_or_else(|| "no denoiser is available".into());
        };
        self.denoise_pinned(pin).ok_or_else(|| {
            let hash = pin.sha256.as_ref().map(|h| format!(" (SHA-256 {h})")).unwrap_or_default();
            format!("Denoise model `{}` version {}{hash} is unavailable. Reinstall that model or choose another for this photo.", pin.id, pin.version)
        })
    }

    /// A lossless conversion leaves the raw data as they were under a new content identity: the photo keeps the
    /// denoised picture its model made, which is renamed to the new identity. The old product stays for Undo.
    pub(crate) fn denoise_carry_over(&mut self, before: &Photo, after: &Photo) {
        if !eligible(before) || !eligible(after) {
            return;
        }
        let Some(dir) = self.denoise_products_dir() else { return };
        let Ok(active) = self.denoise_resolve(&before.develop) else { return };
        let (from_key, to_key) = (
            product_key(&active.fingerprint, before, hot_pixel_share(&before.develop)),
            product_key(&active.fingerprint, after, hot_pixel_share(&after.develop)),
        );
        let (from, to) = (product_path(&dir, &from_key), product_path(&dir, &to_key));
        if from_key == to_key || product::is_current(&to, &to_key) || !product::is_current(&from, &from_key) {
            return;
        }
        if product::rekey(&from, &to, &from_key, &to_key).is_ok() {
            self.denoise.products.insert(to_key);
            self.denoise.dirty = true;
        }
    }

    fn denoise_spec(&self, p: &Photo) -> Option<(DenoiseSpec, String)> {
        let (dir, active) = (self.denoise_products_dir()?, self.denoise_resolve(&p.develop).ok()?);
        let key = product_key(&active.fingerprint, p, hot_pixel_share(&p.develop));
        Some((DenoiseSpec { product: product_path(&dir, &key), key: key.clone(), make: None }, key))
    }

    /// Make the index of ready photos from the products on disk (a directory listing and a hash per photo: no file is
    /// opened). Pictures that appeared or vanished drop the decoded sources they affect. The photo being made is its
    /// job's to report (see [`Self::denoise_check_photo`]).
    pub(crate) fn denoise_reindex(&mut self) {
        self.denoise.dirty = false;
        self.denoise.reindexed = Some((self.catalog.revision, web_time::Instant::now()));
        let running = self.denoise.running.as_ref().map(|r| r.photo);
        let mut now: HashMap<PhotoId, DenoiseSpec> = HashMap::new();
        self.denoise.products.clear();
        if let Some(dir) = self.denoise_products_dir() {
            let names: HashSet<String> =
                products_in(&dir).into_iter().filter_map(|(p, _, _)| p.file_stem().and_then(|s| s.to_str()).map(str::to_string)).collect();
            if !names.is_empty() {
                for p in self.catalog.photos().filter(|p| eligible(p) && running != Some(p.id)) {
                    let Ok(active) = self.denoise_resolve(&p.develop) else { continue };
                    let key = product_key(&active.fingerprint, p, hot_pixel_share(&p.develop));
                    if names.contains(&key) {
                        now.insert(p.id, DenoiseSpec { product: product_path(&dir, &key), key, make: None });
                    }
                }
            }
            self.denoise.products = names;
        }
        let mut changed = false;
        for id in self.media.denoise.ids() {
            if !now.contains_key(&id) {
                self.media.denoise.remove(id);
                self.media.forget_pixels(id);
                changed = true;
            }
        }
        for (id, spec) in now {
            if self.media.denoise.spec(id).is_none_or(|old| old.key != spec.key) {
                self.media.denoise.set(id, spec);
                self.media.forget_pixels(id);
                changed = true;
            }
        }
        if changed {
            self.denoise.generation += 1;
        }
    }

    /// A photo whose file changed (its content key is not the one its index entry was made for) has no picture.
    ///
    /// The photo whose picture is being made is left to its job: the worker saves the picture before it reports, so the
    /// file is on disk while the job still counts as running. Finding it here would make the photo Ready while the session
    /// is busy with it (#719); [`Self::denoise_poll`] makes it Ready in the pump that takes the job's result instead.
    fn denoise_check_photo(&mut self, id: PhotoId) {
        let Some(p) = self.catalog.photo(id).cloned() else { return };
        let Some((spec, _)) = self.denoise_spec(&p) else { return };
        if self.denoise.running.as_ref().is_some_and(|r| r.photo == id && r.key == spec.key) {
            return;
        }
        match self.media.denoise.spec(id) {
            Some(have) if have.key != spec.key => {
                self.media.denoise.remove(id);
                self.media.forget_pixels(id);
                self.denoise.generation += 1;
            }
            None if spec.product.is_file() && product::is_current(&spec.product, &spec.key) => {
                // made by an export, or by another session
                self.denoise.products.insert(spec.key.clone());
                self.media.denoise.set(id, spec);
                self.media.forget_pixels(id);
                self.denoise.generation += 1;
            }
            _ => {}
        }
    }

    /// How photo `id` stands.
    pub fn denoise_photo_state(&self, id: PhotoId) -> PhotoState {
        let Some(p) = self.catalog.photo(id) else { return PhotoState::NotApplicable };
        if !eligible(p) {
            return PhotoState::NotApplicable;
        }
        if self.denoise.active.is_none() {
            // the model in use has not been looked at yet (just started)
            return PhotoState::Idle;
        }
        if let Err(why) = self.denoise_resolve(&p.develop) {
            return PhotoState::Failed { why, unsupported: false };
        }
        if self.denoise_products_dir().is_none() {
            return PhotoState::Failed {
                why: "AI Denoise keeps its pictures in the library folder, and this session has none.".into(),
                unsupported: true,
            };
        }
        let key = self.denoise_spec(p).map(|s| s.1);
        if self.media.denoise.spec(id).is_some_and(|s| Some(&s.key) == key.as_ref()) {
            return PhotoState::Ready;
        }
        if let Some(r) = self.denoise.running.as_ref().filter(|r| r.photo == id && Some(&r.key) == key.as_ref()) {
            return PhotoState::Running { done: r.progress.done.load(Ordering::Relaxed), total: r.progress.total.load(Ordering::Relaxed) };
        }
        if let Some(ahead) = self.denoise.queue.iter().position(|q| *q == id) {
            return PhotoState::Queued { ahead: ahead + usize::from(self.denoise.running.is_some()) };
        }
        match self.denoise.failed.get(&id) {
            Some(f) if Some(&f.key) == key.as_ref() => PhotoState::Failed { why: f.why.clone(), unsupported: f.unsupported },
            _ => PhotoState::Idle,
        }
    }

    /// Ask for photos' pictures to be made (the ones that are not made, queued or known to be impossible). With `retry`
    /// a photo that failed before is tried again. A photo that is not raw is skipped. Returns how many were queued.
    pub(crate) fn denoise_enqueue(&mut self, ids: &[PhotoId], front: bool, retry: bool) -> usize {
        self.denoise_enqueue_within(ids, front, retry, MAX_QUEUE)
    }

    /// Put the photo whose job was stopped first in the queue again. It had left the queue to be made, so a full queue
    /// does not turn it away: with it the queue is at most one photo over its limit, as only one job runs.
    fn denoise_restart(&mut self, id: PhotoId) {
        self.denoise_enqueue_within(&[id], true, false, MAX_QUEUE + 1);
    }

    /// [`Self::denoise_enqueue`] for a queue of at most `limit` photos.
    fn denoise_enqueue_within(&mut self, ids: &[PhotoId], front: bool, retry: bool, limit: usize) -> usize {
        self.denoise_refresh_active(false);
        if self.denoise.active.is_none() || self.denoise_products_dir().is_none() {
            return 0;
        }
        let mut added = 0;
        for id in ids {
            let Some(p) = self.catalog.photo(*id).cloned() else { continue };
            if !eligible(&p) || self.denoise.queue.contains(id) || self.denoise.queue.len() >= limit {
                continue;
            }
            let Some((_, key)) = self.denoise_spec(&p) else { continue };
            // (a job stopped because its picture stopped being the photo's is not making it, whatever its key)
            if self.denoise.running.as_ref().is_some_and(|r| r.photo == *id && r.key == key && !r.superseded)
                || self.media.denoise.spec(*id).is_some_and(|spec| spec.key == key)
            {
                continue;
            }
            if retry {
                self.denoise.failed.remove(id);
            } else if self.denoise.failed.get(id).is_some_and(|f| f.key == key) {
                continue;
            }
            if front {
                self.denoise.queue.push_front(*id);
            } else {
                self.denoise.queue.push_back(*id);
            }
            added += 1;
        }
        added
    }

    /// Stop the job that is running, and with `all` forget everything that waits.
    pub(crate) fn denoise_cancel(&mut self, photo: Option<PhotoId>, all: bool) -> usize {
        let mut n = 0;
        if let Some(r) = &self.denoise.running
            && photo.is_none_or(|p| p == r.photo)
        {
            r.progress.cancel_now();
            n += 1;
        }
        let before = self.denoise.queue.len();
        match photo {
            Some(p) => self.denoise.queue.retain(|q| *q != p),
            None if all => self.denoise.queue.clear(),
            None => {}
        }
        n + before - self.denoise.queue.len()
    }

    /// The photos the automatic queue looks at: the one open and the ones selected, those with a Denoise amount.
    fn denoise_wanted(&self) -> Vec<PhotoId> {
        let Selection { active, ids, .. } = &self.selection;
        active
            .iter()
            .chain(ids.iter().take(AUTO_LOOK))
            .copied()
            .filter(|id| self.catalog.photo(*id).is_some_and(|p| p.develop.denoise_amount() > 0.0))
            .collect()
    }

    fn denoise_job_spec(&self, p: &Photo, settings: &DevelopSettings, parallel: usize) -> Option<JobSpec> {
        let Source::File { path } = &p.source else { return None };
        let active = self.denoise_resolve(settings).ok()?;
        let hot_pixels = hot_pixel_share(settings);
        let key = product_key(&active.fingerprint, p, hot_pixels);
        let product = product_path(&self.denoise_products_dir()?, &key);
        Some(JobSpec {
            path: path.clone(),
            read: self.media.file_bytes.clone(),
            product,
            key,
            manifest: active.manifest.clone(),
            onnx: active.onnx.clone(),
            model: active.model.clone(),
            loader: self.denoise.loader.clone(),
            warm_model: self.denoise.warm_model.clone(),
            parallel,
            run_on: self.denoise.settings.run_on(),
            hot_pixels,
        })
    }

    /// Start the next queued photo on its own thread.
    fn denoise_start_next(&mut self, parallel: usize) {
        while let Some(id) = self.denoise.queue.pop_front() {
            let Some(p) = self.catalog.photo(id).cloned() else { continue };
            if !eligible(&p) {
                continue;
            }
            let Some(spec) = self.denoise_job_spec(&p, &p.develop, parallel) else { continue };
            // another session or an export may have made it since it was queued
            if product::is_current(&spec.product, &spec.key) {
                self.denoise_check_photo(id);
                continue;
            }
            let progress = Arc::new(Progress::default());
            let outcome: Arc<Mutex<Option<Outcome>>> = Arc::new(Mutex::new(None));
            let (key, product) = (spec.key.clone(), spec.product.clone());
            let (worker_progress, worker_outcome) = (progress.clone(), outcome.clone());
            #[cfg(test)]
            let outcome_ready = self.denoise.next_outcome_ready.take();
            let started = std::thread::Builder::new().name("denoise".into()).stack_size(STACK).spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make_product(&spec, Some(&worker_progress))));
                let o = match result {
                    Ok(Ok(_)) => Outcome::Done,
                    Ok(Err(MakeError::Cancelled)) => Outcome::Cancelled,
                    Ok(Err(MakeError::Unsupported(why))) => Outcome::Failed(why, true),
                    Ok(Err(MakeError::Failed(why))) => Outcome::Failed(why, false),
                    Err(_) => Outcome::Failed("the denoiser stopped unexpectedly".into(), false),
                };
                *worker_outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(o);
                #[cfg(test)]
                if let Some(ready) = outcome_ready {
                    let _ = ready.send(());
                }
            });
            match started {
                Ok(_) => {
                    self.denoise.running =
                        Some(Running { photo: id, key, product, progress, outcome, started: web_time::Instant::now(), superseded: false });
                }
                Err(e) => {
                    self.denoise.failed.insert(id, Failure { key, why: format!("could not start the denoiser: {e}"), unsupported: false });
                    continue;
                }
            }
            return;
        }
    }

    /// Take in the running job's result.
    fn denoise_poll(&mut self) {
        let Some(r) = &self.denoise.running else { return };
        let Some(outcome) = r.outcome.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        let Some(r) = self.denoise.running.take() else { return };
        if self.catalog.photo(r.photo).and_then(|p| self.denoise_spec(p)).is_none_or(|(_, key)| key != r.key) {
            // the index left this photo to its job: a picture it already has under its key of now is found here
            self.denoise_check_photo(r.photo);
            self.denoise.generation += 1;
            return;
        }
        match outcome {
            Outcome::Done => {
                self.denoise.made += 1;
                self.denoise_check_photo(r.photo);
                self.denoise_evict(Some(&r.product));
            }
            Outcome::Failed(why, unsupported) => {
                self.denoise.failed.insert(r.photo, Failure { key: r.key, why, unsupported });
            }
            Outcome::Cancelled => {}
        }
        // the picture's state changed: the interface draws it again
        self.denoise.generation += 1;
    }

    /// Keep the cache within its limit: the pictures nobody asks for go first, the oldest first; `keep` (the one just
    /// made) never goes. The index forgets what was deleted.
    pub(crate) fn denoise_evict(&mut self, keep: Option<&Path>) {
        self.denoise_evict_to(self.denoise_cache_limit(), keep);
    }

    /// The cache's size limit in bytes (the default without a models folder).
    pub(crate) fn denoise_cache_limit(&self) -> u64 {
        self.denoise.models_dir.as_deref().map(read_settings).unwrap_or_default().cache_bytes()
    }

    /// [`Self::denoise_evict`] for a limit of `limit` bytes.
    pub(crate) fn denoise_evict_to(&mut self, limit: u64, keep: Option<&Path>) {
        let Some(dir) = self.denoise_products_dir() else { return };
        let mut files = products_in(&dir);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= limit {
            return;
        }
        // the pictures photos use now (a Denoise amount above 0) are the last to go
        let wanted: HashSet<PathBuf> = self
            .media
            .denoise
            .ids()
            .into_iter()
            .filter(|id| self.catalog.photo(*id).is_some_and(|p| p.develop.denoise_amount() > 0.0))
            .filter_map(|id| self.media.denoise.spec(id).map(|s| s.product.clone()))
            .collect();
        files.sort_by_key(|(path, _, modified)| (wanted.contains(path), *modified));
        let mut gone: HashSet<PathBuf> = HashSet::new();
        for (path, size, _) in files {
            if total <= limit {
                break;
            }
            if keep == Some(path.as_path()) {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
                if let Some(key) = path.file_stem().and_then(|s| s.to_str()) {
                    self.denoise.products.remove(key);
                }
                gone.insert(path);
            }
        }
        if gone.is_empty() {
            return;
        }
        self.denoise.eviction_epoch += 1;
        for id in self.media.denoise.ids() {
            if self.media.denoise.spec(id).is_some_and(|s| gone.contains(&s.product)) {
                self.media.denoise.remove(id);
                self.media.forget_pixels(id);
            }
        }
        self.denoise.generation += 1;
    }

    /// Delete every product of this library (they are made again when wanted).
    pub(crate) fn denoise_clear(&mut self) -> (usize, u64) {
        self.denoise_cancel(None, true);
        let (mut files, mut bytes) = (0, 0);
        if let Some(dir) = self.denoise_products_dir() {
            for (path, size, _) in products_in(&dir) {
                if std::fs::remove_file(&path).is_ok() {
                    files += 1;
                    bytes += size;
                }
            }
        }
        self.denoise.failed.clear();
        if files > 0 {
            self.denoise.eviction_epoch += 1;
        }
        self.denoise_reindex();
        (files, bytes)
    }

    /// Per frame: take in what finished, look at what the user is looking at, and keep one job going. Cheap when
    /// nothing is happening (no file is opened unless a photo with a Denoise amount lacks its picture).
    pub(crate) fn denoise_pump(&mut self, pace: Pace) {
        crate::cmd::denoise::finish_downloads(self);
        self.denoise_refresh_active(false);
        // photos that changed (a replaced file has another key) must not keep the picture of what they were
        let stale = !self.media.denoise.is_empty()
            && self.denoise.reindexed.is_none_or(|(rev, at)| rev != self.catalog.revision && at.elapsed() > SETTINGS_TTL);
        if self.denoise.dirty || stale {
            self.denoise_reindex();
        }
        self.denoise_poll();
        if self.denoise.active.is_none() || self.denoise_products_dir().is_none() {
            return;
        }
        let (cap, auto) = (self.denoise.settings.threads, self.denoise.settings.auto());
        let wanted = self.denoise_wanted();
        for id in &wanted {
            self.denoise_check_photo(*id);
        }
        if auto {
            // the photo being edited goes first
            let (open, others): (Vec<PhotoId>, Vec<PhotoId>) = wanted.into_iter().partition(|id| self.selection.active == Some(*id));
            self.denoise_enqueue(&others, false, false);
            self.denoise_enqueue(&open, true, false);
        }
        if self.denoise.running.is_none() && pace != Pace::Pause {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            self.denoise_start_next(pace.parallel(cores, cap));
        }
    }

    /// The statistics `denoise.status` reports besides the queue (reads the cache folder).
    pub(crate) fn denoise_cache_usage(&self) -> (usize, u64) {
        match self.denoise_products_dir() {
            Some(dir) => {
                let files = products_in(&dir);
                (files.len(), files.iter().map(|f| f.1).sum())
            }
            None => (0, 0),
        }
    }

    /// Are pictures made without being asked for photos being looked at (Settings ▸ AI Denoise)?
    pub fn denoise_auto(&self) -> bool {
        self.denoise.settings.auto()
    }

    /// Is a picture being made, or waiting for its turn with a model to make it? (Headless runs wait for this.)
    pub fn denoise_busy(&self) -> bool {
        self.denoise.running.is_some() || (!self.denoise.queue.is_empty() && self.denoise.active.is_some())
    }

    /// Keep AI Denoise's row in the activity stack up to date (each `denoise.pump`): there while a photo is being made or
    /// waits its turn, with the running photo's tiles and its file name; gone when the queue is idle. It has no ✕: what is
    /// made follows the photos' Denoise amounts and Settings ▸ AI Denoise.
    pub(crate) fn denoise_track(&mut self) {
        if !self.denoise_busy() {
            self.denoise.task = None;
            return;
        }
        let task = self.denoise.task.get_or_insert_with(|| {
            let t = self.activity.start("denoise", "AI Denoise", crate::activity::Cancel::No);
            t.set_unit(crate::activity::Unit::Percent);
            t
        });
        match &self.denoise.running {
            Some(r) => {
                task.progress(r.progress.done.load(Ordering::Relaxed) as u64, r.progress.total.load(Ordering::Relaxed) as u64);
                task.detail(self.catalog.photo(r.photo).map_or("", |p| p.file_name.as_str()));
            }
            None => {
                task.progress(0, 0);
                task.detail("");
            }
        }
    }

    /// Seconds the running job has been going, and its progress.
    pub(crate) fn denoise_running_json(&self) -> Value {
        match &self.denoise.running {
            Some(r) => json!({
                "photo": r.photo.0,
                "done": r.progress.done.load(Ordering::Relaxed),
                "total": r.progress.total.load(Ordering::Relaxed),
                "seconds": r.started.elapsed().as_secs_f64(),
            }),
            None => Value::Null,
        }
    }

    pub(crate) fn denoise_note_product(&mut self, key: &str) {
        // A render can arrive after its product was evicted or the library's cache was cleared.
        if !self.denoise.products.contains(key)
            && let Some(dir) = self.denoise_products_dir()
            && product::is_current(&product_path(&dir, key), key)
        {
            self.denoise.products.insert(key.to_owned());
        }
    }

    pub(crate) fn denoise_made(&self) -> u64 {
        self.denoise.made
    }

    /// The running job's product path and key (tests stand in for the worker's save).
    #[cfg(test)]
    pub(crate) fn denoise_running_product(&self) -> Option<(PathBuf, String)> {
        self.denoise.running.as_ref().map(|r| (r.product.clone(), r.key.clone()))
    }

    /// What an export of photo `id` with `settings` needs for its Denoise amount: its denoised picture, made now when the
    /// queue has not got to it. `Ok(None)` when denoise does not apply (amount 0, not a Bayer raw), `Err` when it should
    /// have and cannot (no model chosen, nowhere to keep the picture, the model failing).
    pub(crate) fn denoise_for_export(&mut self, id: PhotoId, settings: &DevelopSettings) -> Result<Option<(DenoiseSpec, PairLoader)>, String> {
        if settings.denoise_amount() <= 0.0 {
            return Ok(None);
        }
        let Some(p) = self.catalog.photo(id).cloned() else { return Ok(None) };
        self.denoise_refresh_active(false);
        if !self.denoise.held_only {
            self.denoise_check_photo(id);
        }
        self.denoise_for_settings(&p, settings, true)
    }

    /// Run `f`, which sets up a render nobody asked for, without opening a denoised picture on this thread.
    pub(crate) fn denoise_held_only<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.denoise.held_only = true;
        let r = f(self);
        self.denoise.held_only = false;
        r
    }

    /// Resolve the settings supplied by a snapshot or an export, independently of the catalog's live edit.
    pub(crate) fn denoise_for_settings(
        &self,
        p: &Photo,
        settings: &DevelopSettings,
        make_missing: bool,
    ) -> Result<Option<(DenoiseSpec, PairLoader)>, String> {
        let Some(loader) = self.media.denoise.loader.clone() else { return Ok(None) };
        if settings.denoise_amount() <= 0.0 || !eligible(p) {
            return Ok(None);
        }
        let name = &p.file_name;
        let active = self.denoise_resolve(settings).map_err(|why| format!("{name}: {why}"))?;
        let dir = self.denoise_products_dir().ok_or_else(|| format!("{name}: Denoise needs a library on disk to keep its pictures in"))?;
        if !make_missing {
            let key = product_key(&active.fingerprint, p, hot_pixel_share(settings));
            let product = product_path(&dir, &key);
            // The index learns of a picture when a render that read it is accepted, or at a reindex. One made since by a
            // render that was not kept, an export or another session is on disk all the same: without this check a
            // variant of these settings would render (and be keyed) as the plain picture until something noticed it (#5543).
            let ready = self.denoise.products.contains(&key) || product::is_current(&product, &key);
            return Ok(ready.then(|| (DenoiseSpec { product, key, make: None }, loader)));
        }
        let Some(job) = self.denoise_job_spec(p, settings, Pace::Full.parallel(std::thread::available_parallelism().map_or(1, |n| n.get()), None))
        else {
            return Ok(None);
        };
        let label = name.clone();
        let spec = job.clone();
        let make: MakeProduct = Arc::new(move || match make_product(&spec, None) {
            Ok(_) => Ok(true),
            Err(MakeError::Unsupported(_)) => Ok(false),
            Err(MakeError::Failed(why)) => Err(format!("{label}: could not denoise: {why}")),
            Err(MakeError::Cancelled) => Err(format!("{label}: denoise was cancelled")),
        });
        Ok(Some((DenoiseSpec { product: job.product, key: job.key, make: Some(make) }, loader)))
    }

    /// The [`MakeProduct`] of an export nobody asked for, which makes nothing: `Ok(true)` when the picture is there,
    /// `Ok(false)` when Denoise does not apply to the file (the export renders it plain), else an error. It reads the
    /// raw file, so it belongs on a worker thread. `None` when there is no picture to ask for.
    pub(crate) fn denoise_without_making(&self, id: PhotoId, settings: &DevelopSettings) -> Option<MakeProduct> {
        let p = self.catalog.photo(id)?;
        let spec = self.denoise_job_spec(p, settings, 1)?;
        let label = p.file_name.clone();
        Some(Arc::new(move || {
            if product::is_current(&spec.product, &spec.key) {
                return Ok(true);
            }
            match sensor_mosaic(&spec, None) {
                Err(MakeError::Unsupported(_)) => Ok(false),
                Err(MakeError::Failed(why)) => Err(format!("{label}: could not denoise: {why}")),
                Ok(_) | Err(MakeError::Cancelled) => Err(crate::export::NOT_DENOISED.into()),
            }
        }))
    }
}
