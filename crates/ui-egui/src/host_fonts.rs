//! The fonts a web host adds ([`lightcraft_engine::host_fonts`]), once their files arrive.
//!
//! The font stack asks for a face by the characters it maps, which for a host's font are known only from the file. This
//! fetcher reads them on the way in. Without that, a character of the font's script that the file lacks would wait for
//! it for good, and the app's own face for that script would never be asked.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use craft::ui::fonts::{FetchDone, FetchWake, FontFetcher};
use lightcraft_engine::ServedFace;
use lightcraft_engine::host_fonts::{MANIFEST_URL, read_coverage};

/// The host's fonts, and the fetcher of these and the app's own served faces.
pub(crate) struct HostFonts {
    fetcher: Arc<dyn FontFetcher>,
    state: Arc<Mutex<State>>,
}

struct State {
    faces: Vec<ServedFace>,
    changed: bool,
}

impl HostFonts {
    pub(crate) fn new(faces: Vec<ServedFace>, fetcher: Arc<dyn FontFetcher>) -> Self {
        Self { fetcher, state: Arc::new(Mutex::new(State { faces, changed: false })) }
    }

    /// The host's fonts as they are known now.
    pub(crate) fn faces(&self) -> Vec<ServedFace> {
        lock(&self.state).faces.clone()
    }

    /// Whether [`Self::faces`] changed since the last call: the font stack is to be installed again.
    pub(crate) fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.state).changed)
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    /// Look into the file fetched for `url`. One that isn't a font is refused: egui would panic on it.
    fn arrived(&mut self, url: &str, integrity: &str, result: Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
        let faces: Vec<&mut ServedFace> = self.faces.iter_mut().filter(|f| f.url == url && f.integrity == integrity).collect();
        if faces.is_empty() {
            return result;
        }
        let bytes = result.inspect_err(|e| log::warn!("lightcraft: {url}, listed in {MANIFEST_URL}, could not be loaded: {e}"))?;
        // the URL names the font within a collection too, so these are one font in several styles
        let read = faces.first().and_then(|face| read_coverage(&bytes, face.index));
        let usable = read.is_some();
        // without a font there is nothing to draw with, so no text asks for it again
        let coverage: &'static [u8] = read.unwrap_or_default().leak();
        for face in faces {
            face.coverage = coverage;
        }
        self.changed = true;
        if !usable {
            log::warn!("lightcraft: {url}, listed in {MANIFEST_URL}, is not a TrueType or OpenType font LightCraft can use");
            return Err(format!("{url} is not a usable font"));
        }
        Ok(bytes)
    }
}

impl FontFetcher for HostFonts {
    fn fetch(&self, url: &'static str, integrity: &'static str, done: FetchDone) {
        let state = Arc::clone(&self.state);
        let read = move |result| {
            // `done` installs fonts, so the lock is let go first
            let result = lock(&state).arrived(url, integrity, result);
            done(result);
        };
        self.fetcher.fetch(url, integrity, Box::new(read));
    }

    fn now(&self) -> f64 {
        self.fetcher.now()
    }

    fn after(&self, seconds: f64, wake: FetchWake) {
        self.fetcher.after(seconds, wake);
    }
}
