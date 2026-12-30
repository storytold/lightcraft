//! Importing a folder while it is still being scanned for its review.
//!
//! A scan lists the whole folder and then reads every file in it before the review can open, which on a
//! network share takes many minutes. Who doesn't need the review orders the import meanwhile
//! ([`EarlyImport::order`]): the scan's own thread turns into the import's
//! ([`scan_or_import`](super::scan_or_import)). It goes on from where the scan is, so what was listed and read already is
//! not listed or read again, and it hands over the photos batch by batch while the rest of the folder is listed.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use super::{ImportJob, Prepared, ScanProgress, batch_size};

/// Takes each batch as it is ready; `false`: nobody takes them any more (the import then stops).
pub type SendBatch = Box<dyn FnMut(Prepared) -> bool + Send>;

pub(super) struct Order {
    pub(super) job: ImportJob,
    pub(super) send: SendBatch,
}

#[derive(Default)]
enum State {
    #[default]
    Scanning,
    Ordered(Box<Order>),
    /// The scan took the order, or ended without one.
    Closed,
}

/// Where a running scan is asked to import what it finds instead (see the module docs).
#[derive(Default)]
pub struct EarlyImport {
    state: Mutex<State>,
    /// `state` is `Ordered`: what the scan looks at between two files.
    ordered: AtomicBool,
}

impl EarlyImport {
    /// Have the scan import with `job` from here on, handing each batch to `send`. The job comes back when the
    /// scan is over already: its output is, or is about to be, with who started it.
    pub fn order(&self, job: ImportJob, send: SendBatch) -> Result<(), Box<ImportJob>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*state, State::Scanning) {
            return Err(Box::new(job));
        }
        *state = State::Ordered(Box::new(Order { job, send }));
        self.ordered.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn ordered(&self) -> bool {
        self.ordered.load(Ordering::Acquire)
    }

    /// The order, if one was made; none can be made any more.
    pub(super) fn close(&self) -> Option<Box<Order>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.ordered.store(false, Ordering::Release);
        match std::mem::replace(&mut *state, State::Closed) {
            State::Ordered(order) => Some(order),
            State::Scanning | State::Closed => None,
        }
    }
}

/// An ordered import at work on the scan's thread.
pub(super) struct Running<'a> {
    pub(super) order: Box<Order>,
    progress: &'a ScanProgress,
    /// Files imported already: the finished walk names them again.
    handled: HashSet<String>,
    /// Files found since the last batch, fewer than make one.
    waiting: VecDeque<String>,
    stopped: bool,
}

impl<'a> Running<'a> {
    pub(super) fn new(order: Box<Order>, progress: &'a ScanProgress) -> Self {
        Running { order, progress, handled: HashSet::new(), waiting: VecDeque::new(), stopped: false }
    }

    /// Import `files` in whole batches; what is left over waits for more, so a tree of small folders isn't
    /// committed a photo at a time. `false`: the import was cancelled or dropped.
    pub(super) fn add(&mut self, files: impl IntoIterator<Item = String>) -> bool {
        for f in files {
            if self.handled.insert(f.clone()) {
                self.order.job.total.fetch_add(1, Ordering::Relaxed);
                self.waiting.push_back(f);
            }
        }
        while self.waiting.len() >= batch_size() && !self.stopped {
            // (from the front of a queue: a flat folder of many thousand files arrives at once)
            let batch = self.waiting.drain(..batch_size()).collect();
            self.batch(batch);
        }
        !self.stopped
    }

    /// Everything was found: import `files` and what still waits.
    pub(super) fn finish(mut self, files: impl IntoIterator<Item = String>) {
        if self.add(files) && !self.waiting.is_empty() {
            let batch = std::mem::take(&mut self.waiting).into();
            self.batch(batch);
        }
    }

    fn batch(&mut self, files: Vec<String>) {
        let Order { job, send } = &mut *self.order;
        let cancel = &self.progress.cancel;
        if cancel.load(Ordering::Relaxed) {
            self.stopped = true;
            return;
        }
        // (a panic is logged; the batches handed over so far stay, and the end says it failed)
        match crate::guard::catch("import", || job.prepare_files(files, cancel)) {
            Ok(prepared) => self.stopped = !send(prepared),
            Err(_) => {
                self.progress.failed.store(true, Ordering::Relaxed);
                self.stopped = true;
            }
        }
    }
}
