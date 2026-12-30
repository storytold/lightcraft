use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::{Desktop, Error, Intent, Link, Opened, Options, RemoteFile, Resolution, Resolved, Result, Saved, SidecarSaved};

/// Work for the background thread, done in order.
#[derive(Clone, Debug)]
pub enum Request {
    Connect(Intent),
    Disconnect,
    Files {
        query: String,
    },
    Open {
        file: RemoteFile,
        sidecar: bool,
    },
    /// The app wrote `path`. Ignored for files that are not linked.
    Saved {
        path: PathBuf,
        autosave: bool,
    },
    /// The app wrote `path`, and a request to send it follows later.
    Noted {
        path: PathBuf,
    },
    SaveNew {
        path: PathBuf,
        name: String,
    },
    SaveSidecar {
        photo: PathBuf,
        sidecar: PathBuf,
    },
    Refresh {
        path: PathBuf,
    },
    Resolve {
        path: PathBuf,
        action: Resolution,
    },
    /// Adds the copy as a separate file, for a save the server refused.
    SaveSeparately {
        path: PathBuf,
    },
    Unlink {
        path: PathBuf,
    },
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Open this address in the system browser.
    Browse(String),
    Connected,
    Files {
        files: Vec<RemoteFile>,
        /// Storage Craft has more than these.
        more: bool,
    },
    Opened(Opened),
    Saved {
        path: PathBuf,
        saved: Saved,
    },
    SidecarSaved {
        path: PathBuf,
        saved: SidecarSaved,
    },
    Refreshed(Resolved),
    Resolved(Resolved),
    Failed {
        path: Option<PathBuf>,
        error: Error,
    },
}

/// What the UI shows between events.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub craft_id: Option<String>,
    pub versioning: bool,
    pub links: Vec<Link>,
    pub busy: bool,
    pub connecting: bool,
}

/// What the worker remembers between requests.
#[derive(Default)]
struct Kept {
    /// New sidecars that could not be sent yet. Linked ones are remembered on disk.
    sidecars: Vec<(PathBuf, PathBuf)>,
    /// The last search, so that a refreshed list still answers it.
    query: String,
}

/// Runs a [`Desktop`] on its own thread.
pub struct Worker {
    requests: Sender<Request>,
    events: Receiver<Event>,
    snapshot: Arc<Mutex<Snapshot>>,
    stop: Arc<AtomicBool>,
}

impl Worker {
    /// `wake` runs after each event, for example to ask for a new frame.
    pub fn start(options: Options, wake: impl Fn() + Send + 'static) -> Result<Self> {
        let mut desktop = Desktop::new(options)?;
        let mut kept = Kept::default();
        let (requests, inbox) = channel::<Request>();
        let (outbox, events) = channel();
        let snapshot = Arc::new(Mutex::new(Snapshot { links: desktop.links().to_vec(), ..Snapshot::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, stopping) = (snapshot.clone(), stop.clone());
        std::thread::Builder::new().name("storage-craft".into()).spawn(move || {
            let publish = |desktop: &Desktop, busy: bool, connecting: bool| {
                let next = Snapshot {
                    craft_id: desktop.craft_id().map(str::to_owned),
                    versioning: desktop.versioning(),
                    links: desktop.links().to_vec(),
                    busy,
                    connecting,
                };
                *shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
                wake();
            };
            while let Ok(request) = inbox.recv() {
                let connecting = matches!(request, Request::Connect(_));
                if connecting {
                    stopping.store(false, Ordering::Relaxed);
                }
                publish(&desktop, true, connecting);
                run(&mut desktop, &mut kept, request, &stopping, &|desktop| publish(desktop, true, false), &mut |event| {
                    let _ = outbox.send(event);
                    wake();
                });
                publish(&desktop, false, false);
            }
        })?;
        Ok(Self { requests, events, snapshot, stop })
    }

    pub fn send(&self, request: Request) {
        let _ = self.requests.send(request);
    }

    /// Stops waiting for the browser.
    pub fn cancel_connect(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel_connect();
    }
}

fn run(desktop: &mut Desktop, kept: &mut Kept, request: Request, stop: &AtomicBool, connected: &dyn Fn(&Desktop), emit: &mut dyn FnMut(Event)) {
    let path = match &request {
        Request::Saved { path, .. }
        | Request::Noted { path }
        | Request::SaveNew { path, .. }
        | Request::Refresh { path }
        | Request::Resolve { path, .. }
        | Request::SaveSeparately { path }
        | Request::Unlink { path } => Some(path.clone()),
        Request::SaveSidecar { sidecar, .. } => Some(sidecar.clone()),
        _ => None,
    };
    if let Err(error) = perform(desktop, kept, request, stop, connected, emit) {
        emit(Event::Failed { path, error });
    }
}

fn perform(
    desktop: &mut Desktop,
    kept: &mut Kept,
    request: Request,
    stop: &AtomicBool,
    connected: &dyn Fn(&Desktop),
    emit: &mut dyn FnMut(Event),
) -> Result<()> {
    match request {
        Request::Connect(intent) => {
            let connect = desktop.begin_connect(intent)?;
            emit(Event::Browse(connect.url.to_string()));
            desktop.finish_connect(connect, stop)?;
            connected(desktop);
            emit(Event::Connected);
            // The waiting saves do not depend on the list.
            if let Err(error) = list(desktop, &kept.query, emit) {
                emit(Event::Failed { path: None, error });
            }
            // Saves made while signed out go now, each with its own result.
            for (photo, sidecar) in std::mem::take(&mut kept.sidecars) {
                if let Err(error) = save_sidecar(desktop, &mut kept.sidecars, photo, sidecar.clone(), emit) {
                    emit(Event::Failed { path: Some(sidecar), error });
                }
            }
            for path in desktop.unsent() {
                save(desktop, path, false, emit);
            }
        }
        Request::Disconnect => desktop.disconnect(),
        Request::Files { query } => {
            kept.query = query;
            list(desktop, &kept.query, emit)?;
        }
        Request::Open { file, sidecar } => emit(Event::Opened(desktop.open(&file, sidecar)?)),
        Request::Saved { path, autosave } => {
            if desktop.note_saved(&path)? {
                save(desktop, path, autosave, emit);
            }
        }
        Request::Noted { path } => {
            desktop.note_saved(&path)?;
        }
        Request::SaveNew { path, name } => {
            let saved = desktop.save_new(&path, &name)?;
            emit(Event::Saved { path, saved });
            // The new file belongs in the list. The save itself worked, so a failure here is not one.
            let _ = list(desktop, &kept.query, emit);
        }
        Request::SaveSidecar { photo, sidecar } => {
            save_sidecar(desktop, &mut kept.sidecars, photo, sidecar, emit)?;
        }
        Request::Refresh { path } => emit(Event::Refreshed(desktop.refresh(&path)?)),
        Request::Resolve { path, action } => emit(Event::Resolved(desktop.resolve(&path, action)?)),
        Request::SaveSeparately { path } => {
            let saved = desktop.save_separately(&path)?;
            emit(Event::Saved { path, saved });
            let _ = list(desktop, &kept.query, emit);
        }
        Request::Unlink { path } => desktop.unlink(&path)?,
    }
    Ok(())
}

fn list(desktop: &mut Desktop, query: &str, emit: &mut dyn FnMut(Event)) -> Result<()> {
    let files = desktop.files(query)?;
    emit(Event::Files { files, more: desktop.more() });
    Ok(())
}

/// Sends a sidecar, or keeps it for the next connection when Storage Craft is out of reach.
fn save_sidecar(
    desktop: &mut Desktop,
    waiting: &mut Vec<(PathBuf, PathBuf)>,
    photo: PathBuf,
    sidecar: PathBuf,
    emit: &mut dyn FnMut(Event),
) -> Result<()> {
    desktop.note_saved(&sidecar)?;
    match desktop.save_sidecar(&photo, &sidecar) {
        Ok(saved) => emit(Event::SidecarSaved { path: sidecar, saved }),
        Err(error) => {
            if matches!(error, Error::SignIn | Error::Offline(_)) && !waiting.iter().any(|(_, held)| *held == sidecar) {
                waiting.push((photo, sidecar));
            }
            return Err(error);
        }
    }
    Ok(())
}

fn save(desktop: &mut Desktop, path: PathBuf, autosave: bool, emit: &mut dyn FnMut(Event)) {
    emit(match desktop.save(&path, autosave) {
        Ok(saved) => Event::Saved { path, saved },
        Err(error) => Event::Failed { path: Some(path), error },
    });
}
