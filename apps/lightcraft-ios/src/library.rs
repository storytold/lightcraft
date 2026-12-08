//! The library kept in the app's Documents folder.

use std::path::Path;

use lightcraft_catalog::Source;
use lightcraft_engine::Session;
use lightcraft_ui_egui::panels::library_problem::LibraryProblem;

fn empty_session() -> Session {
    Session::new().with_fs().with_system_clock()
}

/// Open or create the library. When it can't be opened the session is not saved, and the
/// problem is returned for the app to show.
pub fn open() -> (Session, Option<LibraryProblem>) {
    let Some(home) = std::env::var_os("HOME") else {
        return (empty_session(), Some(LibraryProblem::new("", "There is no folder to keep the library in.")));
    };
    let documents = Path::new(&home).join("Documents");
    let folder = documents.join("Library");
    let mut session = empty_session();
    if let Err(error) = session.open_library(&folder, false) {
        log::error!("can't open the library: {error}");
        return (empty_session(), Some(LibraryProblem::new(folder.to_string_lossy(), error.to_string())));
    }
    relink_moved(&mut session, &documents);
    (session, None)
}

/// iOS can move the app's folder when the app is installed again. The catalog holds full paths,
/// so point photos that were inside the old Documents folder at the same file in this one.
fn relink_moved(session: &mut Session, documents: &Path) {
    let moved: Vec<(u64, String)> = session
        .catalog
        .photos()
        .filter_map(|photo| {
            let Source::File { path } = &photo.source else { return None };
            if Path::new(path).exists() {
                return None;
            }
            let (_, inside) = path.split_once("/Documents/")?;
            let here = documents.join(inside);
            here.is_file().then(|| (photo.id.0, here.to_string_lossy().into_owned()))
        })
        .collect();
    for (id, path) in moved {
        if let Err(error) = session.execute("photo.relink", &serde_json::json!({"id": id, "path": path})) {
            log::warn!("can't relink photo {id}: {error}");
        }
    }
}
