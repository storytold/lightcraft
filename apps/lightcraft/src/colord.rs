//! The ICC profile the desktop assigns to the display (Linux, through colord).
//!
//! GNOME, KDE and most other desktops keep each monitor's profile in colord
//! (`org.freedesktop.ColorManager` on the system bus): Settings ▸ Color writes it there, and a
//! calibrator (DisplayCAL, gnome-color-manager) installs its profile there. While no monitor profile
//! is chosen in Settings ▸ Display, previews are shown through that profile
//! (`Services::screen_profile`). A worker checks for desktop and file changes in automatic mode
//! and wakes the UI when the profile changes. Without colord or a profile, previews stay sRGB.
//!
//! With several displays, the window's own one isn't known here (eframe doesn't say which monitor a
//! window is on), so the profile is used only when every display that has one has the same: a
//! mixed set stays sRGB rather than guess.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedObjectPath;

/// Bound the delay for display changes and calibration software rewriting a profile in place.
const POLL: Duration = Duration::from_secs(3);
/// Check for missed signals as well as changes that do not produce a signal.
const REFRESH: Duration = Duration::from_secs(30);
/// A wait before trying again when colord isn't there (not installed, no system bus).
const RETRY: Duration = Duration::from_secs(30);

const SERVICE: &str = "org.freedesktop.ColorManager";
const DEVICE: &str = "org.freedesktop.ColorManager.Device";
const PROFILE: &str = "org.freedesktop.ColorManager.Profile";

/// Start the reader only when automatic mode is entered. Leaving it drops the worker's stop
/// sender and the old snapshot, so an in-flight query cannot affect a later automatic session.
pub fn service(ctx: egui::Context) -> lightcraft_ui_egui::ScreenProfileWatch {
    let mut automatic = false;
    let mut worker: Option<Worker> = None;
    // After a failed thread spawn, the earliest time to try again.
    let mut retry_at: Option<Instant> = None;
    Box::new(move |enabled| {
        if automatic != enabled {
            automatic = enabled;
            worker = None;
            retry_at = None;
            if enabled {
                worker = Worker::start(ctx.clone());
                retry_at = worker.is_none().then(|| Instant::now() + RETRY);
            }
        } else if enabled && worker.is_none() && retry_at.is_some_and(|at| Instant::now() >= at) {
            worker = Worker::start(ctx.clone());
            retry_at = worker.is_none().then(|| Instant::now() + RETRY);
        }
        // An idle window draws no frame on its own, so ask for the one that retries the start.
        if let Some(at) = retry_at.filter(|_| worker.is_none()) {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        worker.as_ref().and_then(|worker| worker.profile.lock().unwrap_or_else(PoisonError::into_inner).clone())
    })
}

struct Worker {
    profile: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    // Disconnects the receiver as soon as automatic mode ends or the app closes.
    _wake: Arc<mpsc::SyncSender<()>>,
}

impl Worker {
    fn start(ctx: egui::Context) -> Option<Self> {
        let profile = Arc::new(Mutex::new(None));
        let published = Arc::clone(&profile);
        let (wake, receiver) = mpsc::sync_channel(1);
        let wake = Arc::new(wake);
        let signals = Arc::downgrade(&wake);
        if let Err(e) = std::thread::Builder::new().name("colord".into()).spawn(move || watch(&ctx, &published, &receiver, &signals)) {
            log::warn!("screen profile: no colord reader: {e}");
            return None;
        }
        Some(Self { profile, _wake: wake })
    }
}

// Only the UI owns a strong sender. Dropping it interrupts the wait even when colord is silent.
type Wake = Weak<mpsc::SyncSender<()>>;

fn watch(ctx: &egui::Context, published: &Mutex<Option<Arc<Vec<u8>>>>, changes: &mpsc::Receiver<()>, wake: &Wake) {
    let mut file = crate::profile_file::Cached::default();
    let mut connection = None;
    // The last path colord answered with. A passing error keeps checking it instead of dropping the profile,
    // unless the bus then can't be connected to again.
    let mut last_path: Option<PathBuf> = None;
    while wake.strong_count() > 0 {
        if connection.is_none() {
            connection = connect().map(|conn| {
                let subscribed = subscribe(&conn, wake.clone());
                (conn, subscribed)
            });
        }
        let (path, wait) = match &connection {
            Some((conn, subscribed)) => match profile_path(conn, wake) {
                Ok(path) => {
                    last_path.clone_from(&path);
                    (path, if *subscribed { REFRESH } else { POLL })
                }
                Err(zbus::Error::MethodError(name, _, _))
                    if matches!(name.as_str(), "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner") =>
                {
                    last_path = None;
                    (None, RETRY)
                }
                Err(_) => {
                    close(connection.take());
                    (last_path.clone(), POLL)
                }
            },
            None => {
                last_path = None;
                (None, RETRY)
            }
        };
        let deadline = Instant::now() + wait;
        // A calibrator can rewrite the selected file without notifying colord. Check just
        // its metadata between signals, without enumerating the displays again.
        while wake.strong_count() > 0 {
            if file.update(path.as_deref()) {
                *published.lock().unwrap_or_else(PoisonError::into_inner) = file.bytes().cloned();
                ctx.request_repaint();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let delay = if path.is_some() { remaining.min(POLL) } else { remaining };
            if changes.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) || Instant::now() >= deadline {
                break;
            }
        }
    }
    close(connection);
}

fn close(connection: Option<(Connection, bool)>) {
    if let Some((conn, _)) = connection {
        // Release the blocking signal iterator even if the desktop never changes again.
        let _ = conn.close();
    }
}

fn subscribe(conn: &Connection, wake: Wake) -> bool {
    let Ok(signals) = proxy(conn, "/org/freedesktop/ColorManager", SERVICE).and_then(|p| p.receive_all_signals()) else {
        return false;
    };
    std::thread::Builder::new()
        .name("colord-signals".into())
        .spawn(move || {
            for _ in signals {
                let Some(sender) = wake.upgrade() else { break };
                // One pending refresh covers a burst of device and profile changes.
                let _ = sender.try_send(());
            }
        })
        .is_ok()
}

fn connect() -> Option<Connection> {
    zbus::blocking::connection::Builder::system().ok()?.method_timeout(Duration::from_secs(2)).build().ok()
}

fn proxy<'a>(conn: &Connection, path: &'a str, interface: &'static str) -> zbus::Result<Proxy<'a>> {
    zbus::blocking::proxy::Builder::new(conn)
        .destination(SERVICE)?
        .path(path)?
        .interface(interface)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

/// The shared default profile (see the module notes for several displays). An empty or mixed
/// set is a successful answer so the worker continues checking at the normal interval. A failed
/// query of a device or its profile is an error, which the worker answers by asking again soon.
fn profile_path(conn: &Connection, wake: &Wake) -> zbus::Result<Option<PathBuf>> {
    let manager = proxy(conn, "/org/freedesktop/ColorManager", SERVICE)?;
    let devices: Vec<OwnedObjectPath> = manager.call("GetDevicesByKind", &("display",))?;
    let mut files = Vec::new();
    for device in devices.iter().take(64) {
        if wake.strong_count() == 0 {
            break;
        }
        // A failed query is an error, not an empty answer, so the worker asks again after POLL.
        let device = proxy(conn, device.as_str(), DEVICE)?;
        let profiles: Vec<OwnedObjectPath> = device.get_property("Profiles")?;
        // colord lists a device's profiles default first
        let Some(first) = profiles.first() else { continue };
        if wake.strong_count() == 0 {
            break;
        }
        let profile = proxy(conn, first.as_str(), PROFILE)?;
        files.push(profile.get_property::<String>("Filename")?);
    }
    Ok(pick(&files).map(PathBuf::from))
}

/// The profile to use for these displays' profile files: the one they share, `None` with none or
/// with different ones (empty names are ignored).
fn pick(files: &[String]) -> Option<&str> {
    let mut named = files.iter().map(String::as_str).filter(|f| !f.is_empty());
    let first = named.next()?;
    named.all(|f| f == first).then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shared_profile_is_used_and_a_mixed_set_is_not() {
        let s = |v: &[&str]| v.iter().map(|f| f.to_string()).collect::<Vec<_>>();
        assert_eq!(pick(&s(&[])), None);
        assert_eq!(pick(&s(&["/a.icc"])), Some("/a.icc"));
        assert_eq!(pick(&s(&["/a.icc", "", "/a.icc"])), Some("/a.icc"));
        assert_eq!(pick(&s(&["/a.icc", "/b.icc"])), None, "which one the window is on isn't known");
        assert_eq!(pick(&s(&[""])), None);
    }
}
