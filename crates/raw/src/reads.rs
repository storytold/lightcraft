//! Every read `craft-raw` makes of a raw file's image (its header, and its samples too for some formats or modes)
//! for the app goes through here, so each is counted: [`crate::raw_reads_on_this_thread`]. `craft_raw`'s readers
//! are called here and nowhere else in the workspace: the root `clippy.toml` disallows them everywhere, this
//! module alone allows them.
#![allow(clippy::disallowed_methods)]

use craft_raw::{Limits, RawImage, RawInfo, Result};

thread_local! {
    static READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn count() -> u64 {
    READS.with(std::cell::Cell::get)
}

fn counted<T>(read: impl FnOnce() -> T) -> T {
    READS.with(|r| r.set(r.get().saturating_add(1)));
    read()
}

pub(crate) fn decode_with(bytes: &[u8], limits: &Limits) -> Result<RawImage> {
    counted(|| craft_raw::decode_with(bytes, limits))
}

pub(crate) fn probe_info(bytes: &[u8], limits: &Limits) -> Result<RawInfo> {
    counted(|| craft_raw::probe_info_with(bytes, limits))
}

pub(crate) fn decode_reduced(bytes: &[u8], min_long: usize, limits: &Limits) -> Result<Option<RawImage>> {
    counted(|| craft_raw::decode_reduced(bytes, min_long, limits))
}
