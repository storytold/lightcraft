use std::path::PathBuf;
use std::sync::Arc;

use egui::accesskit::Live;
use lightcraft_catalog::fault::{self, Step};
use lightcraft_engine::{DeletionReport, Session};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services, dialogs};

struct LogFault(PathBuf);

impl Drop for LogFault {
    fn drop(&mut self) {
        fault::remove(&self.0);
        fault::write_on_caller(&self.0, false);
    }
}

#[test]
fn deletion_count_and_failed_files_are_announced_through_save_failure_and_recovery() {
    for reported_immediately in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let fault = LogFault(dir.path().canonicalize().unwrap());
        fault::write_on_caller(&fault.0, true);
        let mut session = Session::new();
        session.open_library(&fault.0, false).unwrap();
        let app = LightcraftApp::new(session, Services::default());
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.step();

        fault::install(
            &fault.0,
            Arc::new(|step| match step {
                Step::Write => Err(std::io::Error::other("catalog temporarily unavailable")),
                Step::Sync => Ok(()),
            }),
        );
        let error = h.app.session.execute("album.create", &json!({"name": "Proofs"})).unwrap_err();
        assert!(h.app.session.unsaved().is_some());
        let report = DeletionReport {
            deleted: 2,
            failed: vec!["remaining.jpg: the original changed".into()],
            not_saved: reported_immediately.then(|| error.to_string()),
        };
        let ctx = h.view.ctx.clone();
        dialogs::toast_disk_deletion(&mut h.app, &ctx, &Ok(report));

        let assert_announcement = |h: &Headless, save_failed: bool| {
            let tree = h.view.accesskit.as_ref().expect("AccessKit is enabled");
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.live() == Some(Live::Polite)
                    && node.value().is_some_and(|message| {
                        message.contains("Deleted 2 original")
                            && message.contains("remaining.jpg")
                            && message.contains("catalog temporarily unavailable") == save_failed
                    })
            }));
        };
        h.step();
        assert_announcement(&h, true);

        fault::remove(&fault.0);
        h.app.session.persist().unwrap();
        assert!(h.app.session.unsaved().is_none());
        h.step();
        assert_announcement(&h, false);
    }
}
