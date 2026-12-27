//! Every read `craft-raw` makes of a raw file's image (its header, and its samples too for some formats or modes)
//! for this crate goes through here, so each is counted: [`crate::raw_reads_on_this_thread`]. Call `craft_raw`'s
//! readers through this module, never directly (`tests::every_read_goes_through_here` checks the sources).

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

pub(crate) fn probe_info(bytes: &[u8]) -> Result<RawInfo> {
    counted(|| craft_raw::probe_info(bytes))
}

pub(crate) fn decode_reduced(bytes: &[u8], min_long: usize, limits: &Limits) -> Result<Option<RawImage>> {
    counted(|| craft_raw::decode_reduced(bytes, min_long, limits))
}

#[cfg(test)]
mod tests {
    /// No source of this crate but this one calls `craft-raw`'s readers directly, so none of its reads escapes the
    /// count (a read the count can't see let a second unpacking of a file's samples pass its test unnoticed: #4790).
    /// Each reader counts one read, whether or not the file reads.
    #[test]
    fn each_read_is_counted() {
        let limits = craft_raw::Limits::default();
        let bytes: &[u8] = b"II*\0 not a raw";
        let counted = |read: &dyn Fn()| {
            let before = super::count();
            read();
            super::count() - before
        };
        assert_eq!(counted(&|| drop(super::decode_with(bytes, &limits))), 1);
        assert_eq!(counted(&|| drop(super::probe_info(bytes))), 1);
        assert_eq!(counted(&|| drop(super::decode_reduced(bytes, 8, &limits))), 1);
    }

    #[test]
    fn every_read_goes_through_here() {
        const READERS: [&str; 6] = ["decode", "decode_with", "decode_reduced", "probe_info", "probe_info_with", "orientation"];
        let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("reads.rs") {
                    continue;
                }
                seen += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                for name in READERS {
                    assert!(!text.contains(&format!("craft_raw::{name}(")), "{} calls craft_raw::{name} directly", path.display());
                }
            }
        }
        assert!(seen > 10, "the sources were found: {seen}");
    }
}
