//! Native print destinations for the existing LightCraft sheet composer.
//!
//! The PDF and printer destinations build on Justin Capella's LightCraft #1962.
//! Discovery, controls and submission use the shared Craft printer service.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_print::spool::Spool;
use craft_print::ui::{Destination, Destinations, Feedback, PrintPanel, PrintPanelLayout, Settings, State};
use craft_ui_print::contract::Bind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{LightcraftApp, i18n::tr};

/// A desktop host's print service. The admission lock excludes new submissions once it closes.
#[derive(Clone)]
pub struct PrinterHost {
    spool: Spool,
    closed: Arc<Mutex<bool>>,
}

impl Default for PrinterHost {
    fn default() -> Self {
        Self { spool: Spool::new(craft_host::default_jobs()), closed: Arc::new(Mutex::new(false)) }
    }
}

impl PrinterHost {
    pub(crate) fn shutdown(&self) {
        if let Ok(mut closed) = self.closed.lock() {
            *closed = true;
        }
        self.spool.shutdown();
    }

    pub(crate) fn submit(
        &self,
        pdf: Vec<u8>,
        job: craft_print::Job,
        cancel: &AtomicBool,
        activity: &lightcraft_engine::activity::TaskHandle,
    ) -> Result<String, String> {
        let rx = {
            let closed = self.closed.lock().map_err(|_| tr("Printing is unavailable").to_string())?;
            if *closed || cancel.load(Ordering::Relaxed) {
                return Err(tr("Print cancelled").into());
            }
            self.spool.submit(pdf, job)
        };
        wait_for_spool(&self.spool, rx, cancel, activity)
    }

    pub(crate) fn has_queue(&self, name: &str) -> Result<bool, String> {
        self.spool
            .discover()
            .recv_timeout(Duration::from_secs(10))
            .map(|queues| queues.iter().any(|queue| queue.name == name))
            .map_err(|_| tr("Could not find printers").to_string())
    }
}

fn wait_for_spool(
    spool: &Spool,
    rx: Receiver<Result<String, String>>,
    cancel: &AtomicBool,
    activity: &lightcraft_engine::activity::TaskHandle,
) -> Result<String, String> {
    let mut asked = false;
    loop {
        if !asked && cancel.load(Ordering::Relaxed) {
            let _ = spool.cancel_latest();
            asked = true;
            activity.set_cancellable(false);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Disconnected) => return Err(tr("The print worker stopped without a reply").into()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

pub(crate) struct DestinationState {
    state: State,
    started: bool,
    shrink_to_fit: bool,
}

impl Default for DestinationState {
    fn default() -> Self {
        let mut state = State::default();
        state.settings.destination = Destination::File;
        Self { state, started: false, shrink_to_fit: false }
    }
}

impl DestinationState {
    pub(crate) fn uses_queue(&self) -> bool {
        matches!(&self.state.settings.destination, Destination::Printer(_))
    }

    pub(crate) fn ready(&self) -> bool {
        self.state.ready()
    }

    fn args(&self) -> Option<Value> {
        let Settings { destination: Destination::Printer(printer), copies, collate, duplex, .. } = &self.state.settings else { return None };
        if !self.state.ready() {
            return None;
        }
        let duplex = duplex.and_then(|sides| match sides {
            craft_print::ui::Duplex::Off => Some("oneSided"),
            craft_print::ui::Duplex::LongEdge => Some("longEdge"),
            craft_print::ui::Duplex::ShortEdge => Some("shortEdge"),
            _ => None,
        });
        Some(json!({"printer": printer, "copies": copies, "collate": collate, "duplex": duplex, "shrinkToFit": self.shrink_to_fit}))
    }
}

pub(crate) fn confirm(app: &mut LightcraftApp) -> Result<Value, String> {
    if app.print_destination.uses_queue() {
        let params = app.print_destination.args().ok_or_else(|| tr("Choose an available printer first").to_string())?;
        app.run("app.printQueue", params)
    } else {
        app.run("app.print", json!({}))
    }
}

pub(crate) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let Some(host) = app.services.print_host.as_ref() else { return };
    let destination = &mut app.print_destination;
    if !destination.started {
        destination.started = true;
        destination.state.refresh(&host.spool.discoverer());
    }
    let state = &mut destination.state;
    state.poll(ui.ctx());
    let grayscale = app.session.print.job.grayscale;
    state.settings.grayscale = grayscale;
    let layout = if matches!(&state.settings.destination, Destination::Printer(_)) { PrintPanelLayout::Full } else { PrintPanelLayout::PrinterOnly };
    let discovering = state.discovering();
    let output = PrintPanel::new(Bind::bound(&mut state.settings), &state.printers)
        .destinations(Destinations::PrintersAndFile)
        .layout(layout)
        .discovering(discovering)
        .busy(app.export.is_some())
        .show(ui);
    if output.refresh {
        state.refresh(&host.spool.discoverer());
    }
    match &state.message {
        Some(Feedback::FindingPrinters) => {
            ui.label(tr("Finding printers…"));
        }
        Some(Feedback::NoPrinters) => {
            ui.label(tr("No printers found"));
        }
        Some(Feedback::DiscoveryFailed) => {
            ui.label(tr("Could not find printers"));
        }
        _ => {}
    }
    let chosen_gray = state.settings.grayscale;
    if destination.uses_queue() {
        ui.add_enabled_ui(app.export.is_none(), |ui| ui.checkbox(&mut destination.shrink_to_fit, tr("Fit to Page")));
        if chosen_gray {
            ui.label(tr("Printed pages will be grayscale. The preview shows the color layout."));
        }
    }
    if chosen_gray != grayscale
        && let Err(error) = app.run("print.set", json!({"job": {"grayscale": chosen_gray}}))
    {
        app.toast_error(ui.ctx(), error);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueRequest {
    pub(crate) printer: String,
    #[serde(default = "one_copy")]
    copies: u32,
    #[serde(default = "collated")]
    collate: bool,
    duplex: Option<Sides>,
    #[serde(default)]
    shrink_to_fit: bool,
}

const fn one_copy() -> u32 {
    1
}

const fn collated() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Sides {
    OneSided,
    LongEdge,
    ShortEdge,
}

impl QueueRequest {
    pub(crate) fn parse(params: &Value) -> Result<Self, String> {
        let request: Self = serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        if request.printer.trim().is_empty() || request.printer.chars().any(char::is_control) {
            return Err(tr("Choose an available printer first").into());
        }
        if !(1..=999).contains(&request.copies) {
            return Err(tr("Copies must be between 1 and 999").into());
        }
        Ok(request)
    }

    pub(crate) fn job(self, title: &str, grayscale: bool, paper: (f64, f64)) -> craft_print::Job {
        #[cfg(unix)]
        let media = selected_media(&craft_print::cups::media_catalog(&self.printer), paper);
        #[cfg(not(unix))]
        let media = {
            let _ = paper;
            None
        };
        craft_print::Job {
            printer: Some(self.printer),
            copies: self.copies,
            collate: self.collate,
            duplex: self.duplex.map(|sides| match sides {
                Sides::OneSided => craft_print::Duplex::Off,
                Sides::LongEdge => craft_print::Duplex::LongEdge,
                Sides::ShortEdge => craft_print::Duplex::ShortEdge,
            }),
            scaling: if self.shrink_to_fit { craft_print::Scaling::ShrinkToFit } else { craft_print::Scaling::Exact },
            grayscale,
            grey_pages: grayscale,
            title: title.into(),
            options: media.into_iter().map(|name| ("media".into(), name)).collect(),
            ..Default::default()
        }
    }
}

#[cfg(unix)]
fn selected_media(catalog: &craft_print::cups::MediaCatalog, (width, height): (f64, f64)) -> Option<String> {
    let close = |a: f64, b: f64| (a - b).abs() <= 1.0;
    let mut matching = catalog
        .sizes
        .iter()
        .filter(|size| (close(size.width, width) && close(size.height, height)) || (close(size.height, width) && close(size.width, height)));
    let first = matching.next();
    first
        .into_iter()
        .chain(matching)
        .find(|size| Some(size.key.as_str()) == catalog.default.as_deref())
        .or(first)
        .map(|size| size.key.clone())
        .or_else(|| catalog.custom_media(width, height).or_else(|| catalog.custom_media(height, width)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_print::spool::{Pending, SpoolBackend};

    struct RecordingSpool(Mutex<Vec<(Vec<u8>, craft_print::Job)>>);

    impl SpoolBackend for RecordingSpool {
        fn printers(&self) -> Option<Vec<craft_print::Printer>> {
            Some(vec![craft_print::Printer { name: "Test Queue".into(), description: "Test Queue".into(), default: true, two_sided: None }])
        }

        fn prepare(&self, pdf: Vec<u8>, job: craft_print::Job) -> Pending {
            self.0.lock().unwrap().push((pdf, job));
            Pending { cancel: Box::new(|| false), run: Box::new(|| Ok("test-queue-1".into())), waits_after_cancel: false }
        }
    }

    #[test]
    fn queue_submission_forwards_the_rendered_pdf_and_refuses_work_after_shutdown() {
        let backend = Arc::new(RecordingSpool(Mutex::new(Vec::new())));
        let host = PrinterHost { spool: Spool::with_backend(Arc::new(craft_host::InlineJobs), backend.clone()), closed: Arc::new(Mutex::new(false)) };
        assert!(host.has_queue("Test Queue").unwrap());
        assert!(!host.has_queue("Removed").unwrap());
        let request = QueueRequest::parse(&json!({"printer": "Test Queue", "copies": 2, "collate": false, "duplex": "shortEdge"})).unwrap();
        let job = request.job("Test print", true, (612.0, 792.0));
        let activity = lightcraft_engine::activity::Activity::default();
        let guard = activity.start("export", "Printing", lightcraft_engine::activity::Cancel::No);
        let cancel = AtomicBool::new(true);
        let pdf = b"%PDF-1.7".to_vec();
        assert!(host.submit(pdf.clone(), job.clone(), &cancel, &guard.handle()).is_err());
        assert!(backend.0.lock().unwrap().is_empty());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(host.submit(pdf.clone(), job.clone(), &cancel, &guard.handle()).unwrap(), "test-queue-1");
        host.shutdown();
        assert!(host.submit(pdf.clone(), job, &cancel, &guard.handle()).is_err());
        let submissions = backend.0.lock().unwrap();
        let [(bytes, sent)] = submissions.as_slice() else { panic!("expected one submission") };
        assert_eq!(bytes, &pdf);
        assert_eq!(sent.printer.as_deref(), Some("Test Queue"));
        assert_eq!(sent.copies, 2);
        assert!(!sent.collate);
        assert_eq!(sent.duplex, Some(craft_print::Duplex::ShortEdge));
        assert!(sent.grayscale && sent.grey_pages);
    }

    #[cfg(unix)]
    #[test]
    fn landscape_uses_the_matching_queue_key_and_not_the_default_size() {
        use craft_print::cups::{MediaCatalog, MediaSize};

        let catalog = MediaCatalog {
            sizes: vec![
                MediaSize { key: "iso_a4_210x297mm".into(), label: "A4".into(), width: 595.28, height: 841.89 },
                MediaSize { key: "na_letter_8.5x11in".into(), label: "Letter".into(), width: 612.0, height: 792.0 },
            ],
            default: Some("iso_a4_210x297mm".into()),
            ..Default::default()
        };
        assert_eq!(selected_media(&catalog, (792.0, 612.0)).as_deref(), Some("na_letter_8.5x11in"));
        assert!(selected_media(&catalog, (100.0, 100.0)).is_none());
    }
}
