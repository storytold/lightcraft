use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::links::Links;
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
    /// The app wrote a photo's sidecar, and a request to send it follows later.
    NoteSidecar {
        photo: PathBuf,
        sidecar: PathBuf,
        /// The photo version the edits were made for. `None` is the one here now.
        version: Option<String>,
    },
    /// The app moved or renamed these files, each given as from and to.
    Moved {
        files: Vec<(PathBuf, PathBuf)>,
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

/// Runs a [`Desktop`] on its own thread.
pub struct Worker {
    requests: Sender<Request>,
    events: Receiver<Event>,
    snapshot: Arc<Mutex<Snapshot>>,
    stop: Arc<AtomicBool>,
    folder: PathBuf,
}

impl Worker {
    /// `wake` runs after each event, for example to ask for a new frame.
    pub fn start(options: Options, wake: impl Fn() + Send + 'static) -> Result<Self> {
        let folder = options.folder.clone();
        let mut desktop = Desktop::new(options)?;
        // The last search, so that a refreshed list still answers it.
        let mut query = String::new();
        let (requests, inbox) = channel::<Request>();
        let (outbox, events) = channel();
        let snapshot = Arc::new(Mutex::new(Snapshot { links: desktop.links().to_vec(), ..Snapshot::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, stopping) = (snapshot.clone(), stop.clone());
        std::thread::Builder::new().name("storage-craft".into()).spawn(move || {
            let publish = |desktop: &mut Desktop, busy: bool, connecting: bool| {
                // Held while the links are read, so that a move meanwhile is not taken back.
                let mut shared = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *shared = Snapshot {
                    craft_id: desktop.craft_id().map(str::to_owned),
                    versioning: desktop.versioning(),
                    links: desktop.current_links(),
                    busy,
                    connecting,
                };
                drop(shared);
                wake();
            };
            while let Ok(request) = inbox.recv() {
                let connecting = matches!(request, Request::Connect(_));
                if connecting {
                    stopping.store(false, Ordering::Relaxed);
                }
                publish(&mut desktop, true, connecting);
                run(&mut desktop, &mut query, request, &stopping, &|desktop| publish(desktop, true, false), &mut |event| {
                    let _ = outbox.send(event);
                    wake();
                });
                publish(&mut desktop, false, false);
            }
        })?;
        Ok(Self { requests, events, snapshot, stop, folder })
    }

    /// Queues `request`. That a file was saved or moved is on disk before this returns, because the app may quit while
    /// the request waits behind a transfer.
    pub fn send(&self, request: Request) {
        if let Request::Moved { files } = &request {
            let mut snapshot = self.snapshot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Ok(mut links) = Links::open(&self.folder)
                && links.follow(files).is_ok()
            {
                snapshot.links = links.all;
                return;
            }
        }
        // The thread does the same when it gets there, and reports what fails.
        let _ = match &request {
            Request::Saved { path, .. } | Request::Noted { path } => Links::open(&self.folder).and_then(|mut links| links.note(path)),
            Request::NoteSidecar { photo, sidecar, version } => {
                Links::open(&self.folder).and_then(|mut links| links.note_sidecar(photo, sidecar, version.clone()))
            }
            _ => Ok(false),
        };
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

fn run(
    desktop: &mut Desktop,
    query: &mut String,
    request: Request,
    stop: &AtomicBool,
    connected: &dyn Fn(&mut Desktop),
    emit: &mut dyn FnMut(Event),
) {
    let path = match &request {
        Request::Saved { path, .. }
        | Request::Noted { path }
        | Request::SaveNew { path, .. }
        | Request::Refresh { path }
        | Request::Resolve { path, .. }
        | Request::SaveSeparately { path }
        | Request::Unlink { path } => Some(path.clone()),
        Request::SaveSidecar { sidecar, .. } | Request::NoteSidecar { sidecar, .. } => Some(sidecar.clone()),
        _ => None,
    };
    if let Err(error) = perform(desktop, query, request, stop, connected, emit) {
        emit(Event::Failed { path, error });
    }
}

fn perform(
    desktop: &mut Desktop,
    query: &mut String,
    request: Request,
    stop: &AtomicBool,
    connected: &dyn Fn(&mut Desktop),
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
            if let Err(error) = list(desktop, query, emit) {
                emit(Event::Failed { path: None, error });
            }
            // Saves made while signed out go now, each with its own result.
            for path in desktop.unsent() {
                save(desktop, path, false, emit);
            }
        }
        Request::Disconnect => desktop.disconnect(),
        Request::Files { query: wanted } => {
            *query = wanted;
            list(desktop, query, emit)?;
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
            let _ = list(desktop, query, emit);
        }
        Request::SaveSidecar { photo, sidecar } => {
            // Moved or deleted since. A moved one is sent from its new place.
            if !sidecar.try_exists()? {
                return Ok(());
            }
            let saved = desktop.save_sidecar(&photo, &sidecar)?;
            emit(Event::SidecarSaved { path: sidecar, saved });
        }
        Request::NoteSidecar { photo, sidecar, version } => {
            desktop.note_sidecar(&photo, &sidecar, version)?;
        }
        Request::Moved { files } => desktop.moved(&files)?,
        Request::Refresh { path } => emit(Event::Refreshed(desktop.refresh(&path)?)),
        Request::Resolve { path, action } => emit(Event::Resolved(desktop.resolve(&path, action)?)),
        Request::SaveSeparately { path } => {
            let saved = desktop.save_separately(&path)?;
            emit(Event::Saved { path, saved });
            let _ = list(desktop, query, emit);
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

fn save(desktop: &mut Desktop, path: PathBuf, autosave: bool, emit: &mut dyn FnMut(Event)) {
    emit(match desktop.save(&path, autosave) {
        Ok(saved) => Event::Saved { path, saved },
        Err(error) => Event::Failed { path: Some(path), error },
    });
}
