//! Proxy pixels must keep the interpretation that decoded them, including across Undo and offline use.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use lightcraft_catalog::{Op, Photo, PhotoId};
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

use crate::Session;
use crate::media::SourceLevel;

struct Lib {
    s: Session,
    dir: super::TestDir,
    file: PathBuf,
    id: PhotoId,
}

impl Lib {
    fn new(name: &str, sensor: bool) -> Self {
        let dir = super::TestDir::new(&format!("smart-interpretation-{name}"));
        let file = dir.join("sensor.dng");
        std::fs::write(&file, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(dir.join("library"), false).unwrap();
        let r = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = PhotoId(r["imported"][0].as_u64().unwrap());
        let mut x = Self { s, dir, file, id };
        if !sensor {
            x.set_preview(true, false);
        }
        x
    }

    fn photo(&self) -> Arc<Photo> {
        self.s.catalog.photo(self.id).unwrap().clone()
    }

    fn smart_dir(&self) -> PathBuf {
        self.s.media.smart_dir.clone().unwrap()
    }

    fn set_preview(&mut self, preview: bool, undo: bool) {
        let p = self.photo();
        let flag = preview.then(|| "previous decoder".into());
        let op = Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_checked: p.preview_stamp(&flag),
            preview_only: flag,
        };
        if undo {
            self.s.commit("Source interpretation", op).unwrap();
        } else {
            self.s.apply_system(op).unwrap();
            self.s.media.forget(p.id);
        }
    }

    /// As a raw added headers-only: no content hash, so its files are keyed by its path and size, and the file it
    /// was read from is recorded so that Reload and Recheck keep that key while the file is unchanged.
    fn make_header_probed(&mut self) {
        let mut p = (*self.photo()).clone();
        let modified = std::fs::metadata(&self.file).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap();
        let lightcraft_catalog::Source::File { path } = &p.source else { panic!("a file") };
        p.header_probe_source = Some(Box::new(lightcraft_catalog::HeaderProbeSource { path: path.clone(), modified }));
        p.content_hash = None;
        self.s.apply_system(Op::RemovePhoto { id: p.id }).unwrap();
        self.s.apply_system(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        self.s.media.forget(self.id);
        assert!(self.photo().content_hash.is_none() && self.photo().header_probe_source.is_some());
    }

    fn build(&mut self) -> Value {
        self.s.execute("library.smartPreviews", &json!({"id": self.id.0})).unwrap()
    }

    fn status(&mut self) -> bool {
        self.s.execute("photo.smartPreview", &json!({"id": self.id.0})).unwrap()["smartPreview"].as_bool().unwrap()
    }

    fn offline_source(&mut self) -> Result<crate::media::DecodedSource, String> {
        let photo = self.photo();
        self.s.media.forget(self.id);
        self.s.media.source_ref(&photo, SourceLevel::Preview).load_source()
    }
}

fn old_path(dir: &Path, photo: &Photo, flat: bool) -> PathBuf {
    let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(photo)).finish();
    let name = format!("{:032x}.lcsp", hash.0);
    if flat { dir.join(name) } else { dir.join(&name[..2]).join(name) }
}

fn write_proxy(path: &Path, info: Option<&SourceInfo>, stale: bool) -> Vec<u8> {
    let mut bytes = crate::smart::encode(&Rgb32f::filled(48, 32, [0.2, 0.4, 0.6]), info).unwrap();
    if stale {
        let (start, end, mut header) = header(&bytes);
        header["enc"] = json!(0);
        bytes.splice(start..end, header.to_string().bytes());
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

fn header(bytes: &[u8]) -> (usize, usize, Value) {
    let start = b"LCSP1\n".len();
    let end = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
    (start, end, serde_json::from_slice(&bytes[start..end]).unwrap())
}

fn write_pre_facts_proxy(path: &Path, version: Option<u64>) -> Vec<u8> {
    let mut bytes = crate::smart::encode(&Rgb32f::filled(48, 32, [0.2, 0.4, 0.6]), None).unwrap();
    let (start, end, _) = header(&bytes);
    let mut h = json!({"w": 48, "h": 32, "scale": 1.0});
    if let Some(version) = version {
        h["enc"] = json!(version);
    }
    bytes.splice(start..end, h.to_string().bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

fn wait_build(s: &Session) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.preview_build.as_ref().is_some_and(|state| state.running()) {
        assert!(Instant::now() < deadline, "the proxy build finished");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn pre_facts_sensor_proxy_stays_usable_offline() {
    for (version, flat) in [(None, true), (Some(2), false)] {
        let mut x = Lib::new(&format!("legacy-sensor-{version:?}"), true);
        let photo = x.photo();
        let dir = x.smart_dir();
        let legacy = old_path(&dir, &photo, flat);
        let bytes = write_pre_facts_proxy(&legacy, version);
        std::fs::remove_file(&x.file).unwrap();

        let status = x.s.execute("photo.smartPreview", &json!({"id": x.id.0})).unwrap();
        assert_eq!(status, json!({"smartPreview": true, "originalOnline": false}));
        let source = x.offline_source().unwrap();
        assert!(source.from_proxy && source.info.is_none());
        assert!(source.info_or(crate::media::source_info(&photo)).raw);

        let (wake, receive) = mpsc::channel();
        x.s.media.smart_availability.run_in_background(Arc::new(move || {
            let _ = wake.send(());
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !x.s.media.smart_availability.exists(&dir, &photo) {
            let remaining = deadline.checked_duration_since(Instant::now()).expect("the worker validates the legacy proxy");
            receive.recv_timeout(remaining).unwrap();
        }
        assert!(x.offline_source().unwrap().from_proxy);
        let build = x.build();
        assert_eq!(build["staleKept"], 1, "{build}");
        crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
        assert!(x.status());
        assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
        assert!(!crate::smart::sharded_file_path(&dir, &photo).exists());
    }
}

#[test]
fn pre_facts_exception_requires_legacy_sensor_identity_and_a_clean_header() {
    for case in ["current-key", "preview-only", "orf", "v3", "bad-version", "zero-tail", "bad-tail", "preview-facts"] {
        let mut x = Lib::new(case, case != "preview-only");
        if case == "orf" {
            let photo = x.photo();
            x.s.catalog
                .apply(Op::Relink { id: x.id, file_name: "offline.orf".into(), source: photo.source.clone(), format: Some("oRf".into()), kind: None })
                .unwrap();
        }
        let photo = x.photo();
        let dir = x.smart_dir();
        let path = if case == "current-key" { crate::smart::sharded_file_path(&dir, &photo) } else { old_path(&dir, &photo, true) };
        let mut bytes = write_proxy(&path, (case == "preview-facts").then_some(&SourceInfo::default()), false);
        let (start, end, mut h) = header(&bytes);
        h["enc"] = match case {
            "bad-version" => json!("2"),
            "v3" => json!(3),
            _ => json!(2),
        };
        match case {
            "zero-tail" => h["tail"] = json!(0),
            "bad-tail" => h["tail"] = json!(null),
            _ => {}
        }
        bytes.splice(start..end, h.to_string().bytes());
        std::fs::write(&path, &bytes).unwrap();
        std::fs::remove_file(&x.file).unwrap();

        let preview = crate::smart::PreviewPath::new(&dir, &photo);
        assert!(!preview.has_candidate(), "{case}");
        assert!(!x.s.media.smart_availability.exists(&dir, &photo), "{case}");
        assert!(!x.status(), "{case}");
        assert!(x.offline_source().is_err(), "{case}");
    }
}

#[test]
fn raw_smart_build_requires_facts_from_the_fresh_original() {
    let mut x = Lib::new("missing-facts", true);
    let original = x.s.media.file_loader.clone().unwrap();
    x.s.media.insert(x.id, SourceLevel::Preview, Arc::new(Rgb32f::filled(48, 32, [0.7; 3])));
    x.s.media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::filled(48, 32, [0.7; 3]), SourceInfo::default()))));
    let r = x.build();
    assert_eq!(r["built"], 0, "unverified original pixels must not be labelled sensor-derived: {r}");
    assert!(r["failed"][0][1].as_str().unwrap().contains("Reload"), "{r}");
    assert!(!x.status());

    x.s.media.file_loader = Some(original);
    let r = x.build();
    assert_eq!(r["built"], 1, "a verified fresh decode can build despite the unfactored cache: {r}");
    assert!(x.status());
}

#[test]
fn a_damaged_proxy_with_an_offline_original_does_not_repeat_the_opening_scan() {
    let mut x = Lib::new("offline-damaged", true);
    let path = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"incomplete").unwrap();
    let online = x.dir.join("offline.dng");
    std::fs::rename(&x.file, &online).unwrap();
    crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
    assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).is_none());
    assert!(!x.status());
    assert!(!x.build()["failed"].as_array().unwrap().is_empty());
    std::fs::rename(online, &x.file).unwrap();
    assert_eq!(x.build()["built"], 1);
    assert!(x.status());
}

#[test]
fn opening_refresh_keeps_a_usable_flat_proxy_if_the_shard_cannot_be_written() {
    let mut x = Lib::new("refresh-write-error", true);
    let dir = x.smart_dir();
    let target = crate::smart::sharded_file_path(&dir, &x.photo());
    let flat = dir.join(target.file_name().unwrap());
    let bytes = write_proxy(&flat, Some(&SourceInfo { raw: true, ..Default::default() }), true);
    std::fs::create_dir_all(&target).unwrap();
    crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
    assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).is_none());
    assert_eq!(std::fs::read(&flat).unwrap(), bytes);
    assert!(x.status());
    assert!(!x.build()["failed"].as_array().unwrap().is_empty(), "an explicit retry reports the write failure");
}

#[test]
fn stale_interpretation_mismatch_does_not_complete_the_refresh() {
    let mut x = Lib::new("stale-mismatch", false);
    let dir = x.smart_dir();
    let path = crate::smart::sharded_file_path(&dir, &x.photo());
    let bytes = write_proxy(&path, Some(&Default::default()), true);
    let r = x.build();
    assert_eq!((r["built"].clone(), r["staleKept"].clone()), (json!(0), json!(0)), "{r}");
    assert!(r["failed"][0][1].as_str().unwrap().contains("Reload"), "{r}");
    let loader = x.s.media.file_loader.clone().unwrap();
    let original = loader.clone();
    let activity = x.s.activity.clone();
    x.s.media.file_loader = Some(Arc::new(move |path, edge, options| {
        assert!(activity.list().iter().any(|row| row.kind == "smartPreviews"), "the opening refresh holds an activity row");
        assert!(!activity.lane_busy(crate::activity::Lane::Previews), "queued user builds can start during the scan");
        loader(path, edge, options)
    }));
    crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
    x.s.media.file_loader = Some(original);
    assert!(!crate::smart::look_checked(&dir), "a mismatch must not complete the opening refresh");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "background": true})).unwrap();
    wait_build(&x.s);
    let progress = x.s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!(progress["failed"], 1);
    assert!(progress["error"].as_str().unwrap().contains("Reload"), "{progress}");
}

#[test]
fn a_newer_incompatible_proxy_at_the_write_destination_is_preserved() {
    let mut x = Lib::new("newer-incompatible", true);
    let path = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let mut bytes = write_proxy(&path, Some(&SourceInfo { raw: false, ..Default::default() }), false);
    let (start, end, mut h) = header(&bytes);
    h["source_version"] = json!(crate::smart::SOURCE_VERSION + 1);
    bytes.splice(start..end, h.to_string().bytes());
    std::fs::write(&path, &bytes).unwrap();
    assert!(crate::smart::from_newer_build(&path));
    let report = x.build();
    assert_eq!(report["built"], 0);
    assert_eq!(report["newerKept"], 1);
    assert!(report["failed"][0][1].as_str().unwrap().contains("Kept the newer smart preview"));
    assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().is_ok());
    assert!(!crate::smart::look_checked(&x.smart_dir()), "an unreadable proxy leaves the refresh pending");
    x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "background": true})).unwrap();
    wait_build(&x.s);
    let progress = x.s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!(progress["failed"], 1);
    assert!(progress["error"].as_str().unwrap().contains("Kept the newer smart preview"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn queued_preview_jobs_revalidate_the_proxy_before_using_its_pixels() {
    let mut x = Lib::new("deferred-preview", true);
    let path = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false);
    std::fs::remove_file(&x.file).unwrap();
    let jobs = crate::cmd::previews::jobs_for(&mut x.s, x.id, None);
    assert!(!jobs.is_empty());
    write_proxy(&path, Some(&SourceInfo { raw: false, ..Default::default() }), false);
    for job in jobs {
        assert!(job.source.load_source().is_err(), "queued jobs must not retain old pixels");
    }
}

#[test]
fn loupe_writes_cached_proxy_pixels_under_a_separate_key_after_discard() {
    let mut x = Lib::new("cached-loupe", true);
    let path = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false);
    std::fs::remove_file(&x.file).unwrap();
    let first = x.s.loupe_job(x.id, 48, 32, true).unwrap().run();
    assert!(first.loaded.as_ref().is_some_and(|source| source.from_proxy));
    x.s.accept(&first);
    std::fs::remove_file(&path).unwrap();
    let next = x.s.loupe_job(x.id, 48, 32, true).unwrap();
    assert!(matches!(next.source, crate::media::SourceRef::Loaded(ref source) if source.from_proxy));
    let original = next.original_keys.view.expect("the original key remains a read fallback");
    assert_ne!(next.view_cache.unwrap().1, original);
}

#[test]
fn an_offline_render_from_the_old_interpretation_does_not_reenter_the_cache() {
    let mut x = Lib::new("stale-render", false);
    let path = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    write_proxy(&path, Some(&SourceInfo { raw: false, ..Default::default() }), false);
    std::fs::remove_file(&x.file).unwrap();
    let old = x.s.render_job(x.id, 48, 32, false, true).unwrap().run();
    assert!(old.loaded.as_ref().is_some_and(|s| s.from_proxy));
    x.set_preview(false, true);
    x.s.accept(&old);
    assert!(!x.s.media.has_source(x.id, old.level));
}

#[test]
fn undo_during_a_build_cannot_overwrite_another_interpretation() {
    let mut x = Lib::new("undo-worker", false);
    let preview = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let bytes = write_proxy(&preview, Some(&Default::default()), true);
    x.set_preview(false, true);
    let sensor = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let (entered, receive_entered) = mpsc::channel();
    let (release, receive_release) = mpsc::channel();
    let receive_release = Mutex::new(receive_release);
    x.s.media.file_loader = Some(Arc::new(move |_, _, _| {
        entered.send(()).unwrap();
        receive_release.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
        Ok((Rgb32f::filled(48, 32, [0.7; 3]), SourceInfo { raw: true, ..Default::default() }))
    }));
    x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "background": true})).unwrap();
    receive_entered.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(x.s.activity.list().iter().any(|row| row.kind == "smartPreviews"));
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert!(x.photo().preview_only.is_some());
    release.send(()).unwrap();
    wait_build(&x.s);
    assert_eq!(std::fs::read(&preview).unwrap(), bytes, "the old job only writes its captured sensor identity");
    assert!(crate::smart::load(&sensor).unwrap().info.unwrap().raw);
    std::fs::remove_file(&x.file).unwrap();
    assert!(!x.offline_source().unwrap().info.unwrap().raw);
    x.s.execute("edit.redo", &json!({})).unwrap();
    assert!(x.offline_source().unwrap().info.unwrap().raw);
}

#[test]
fn relink_ignores_wrong_destination_pixels_and_preserves_undo_files() {
    let mut x = Lib::new("relink-files", false);
    let old = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let old_bytes = write_proxy(&old, Some(&Default::default()), false);
    let target = x.dir.join("destination.dng");
    std::fs::write(&target, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata { iso: Some(200), ..Default::default() })).unwrap();
    let r = x.s.execute("library.import", &json!({"paths": [target.to_string_lossy()]})).unwrap();
    let destination = PhotoId(r["imported"][0].as_u64().unwrap());
    assert_ne!(
        crate::media::content_key(&x.photo()),
        crate::media::content_key(x.s.catalog.photo(destination).unwrap()),
        "Relink changes content identities"
    );
    let legacy = old_path(&x.smart_dir(), x.s.catalog.photo(destination).unwrap(), true);
    let legacy_bytes = write_proxy(&legacy, Some(&Default::default()), false);
    let relinked = x.s.execute("photo.relink", &json!({"id": x.id.0, "path": target.to_string_lossy()})).unwrap();
    // the photo has a Smart Preview the sensor can't use, so Relink holds it (#7189) and Reload builds the replacement
    assert!(!x.photo().develops_raw(), "{relinked}");
    x.s.execute("photo.reload", &json!({"ids": [x.id.0]})).unwrap();
    assert!(x.photo().develops_raw());
    // the preview pixels never stand in for the sensor's
    assert!(x.status());
    let sensor = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let sensor_bytes = std::fs::read(&sensor).unwrap();
    assert!(crate::smart::load(&sensor).unwrap().info.unwrap().raw);
    assert_eq!(std::fs::read(&old).unwrap(), old_bytes);
    assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes);
    std::fs::remove_file(&x.file).unwrap();
    std::fs::remove_file(&target).unwrap();
    // A later invalid op rolls the raw→preview edit back without deleting offline-only pixels.
    let before = x.s.catalog.to_snapshot();
    assert!(
        x.s.commit(
            "Invalid interpretation edit",
            Op::Batch {
                ops: vec![
                    Op::SetContent {
                        id: x.id,
                        width: 9,
                        height: 9,
                        file_size: 1,
                        content_hash: Some("changed".into()),
                        preview_only: Some("changed interpretation".into()),
                        preview_checked: "".into()
                    },
                    Op::RemovePhoto { id: PhotoId(u64::MAX) },
                ]
            }
        )
        .is_err()
    );
    assert_eq!(x.s.catalog.to_snapshot(), before);
    assert_eq!(std::fs::read(&old).unwrap(), old_bytes);
    assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes);
    assert_eq!(std::fs::read(&sensor).unwrap(), sensor_bytes);
    assert!(x.offline_source().unwrap().info.unwrap().raw);
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert!(!x.offline_source().unwrap().info.unwrap().raw);
    x.s.execute("edit.redo", &json!({})).unwrap();
    assert!(x.offline_source().unwrap().info.unwrap().raw);
}

#[test]
fn rebuilding_preserves_content_only_legacy_bytes() {
    for flat in [false, true] {
        let mut x = Lib::new(&format!("rebuild-{flat}"), true);
        let legacy = old_path(&x.smart_dir(), &x.photo(), flat);
        let bytes = write_proxy(&legacy, Some(&SourceInfo { raw: true, ..Default::default() }), true);
        assert_eq!(x.build()["built"], 1);
        assert_eq!(std::fs::read(&legacy).unwrap(), bytes, "a rebuild cannot replace another interpretation's pixels");
        let current = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
        assert!(crate::smart::load(&current).unwrap().info.unwrap().raw);
        assert!(!crate::smart::is_stale(&current));
    }
}

#[test]
fn build_repairs_or_rejects_undecodable_candidates() {
    for offline in [false, true] {
        for stale in [false, true] {
            for fallback in [false, true] {
                let mut x = Lib::new(&format!("corrupt-{offline}-{stale}-{fallback}"), true);
                let photo = x.photo();
                let dir = x.smart_dir();
                let current = crate::smart::sharded_file_path(&dir, &photo);
                let info = SourceInfo { raw: true, ..Default::default() };
                let mut bytes = write_proxy(&current, Some(&info), stale);
                let (_, end, head) = header(&bytes);
                let tail = bytes.len() - head["tail"].as_u64().unwrap() as usize;
                bytes[end + 3..tail - 2].fill(0); // SOI/EOI remain valid; actual JPEG decoding must reject it.
                std::fs::write(&current, bytes).unwrap();
                assert!(crate::smart::is_valid(&current));
                let reason = crate::smart::load(&current).err().unwrap();
                let error = crate::smart::PreviewPath::new(&dir, &photo).load().err().unwrap();
                assert!(error.contains(&reason) && error.contains(current.to_str().unwrap()), "{error}");
                if fallback {
                    write_proxy(&old_path(&dir, &photo, true), Some(&info), stale);
                }
                if offline {
                    std::fs::remove_file(&x.file).unwrap();
                }
                let r = x.build();
                let usable = !offline || fallback;
                assert_eq!(r["built"], usize::from(usable), "{offline}/{stale}/{fallback}: {r}");
                assert_eq!(r["failed"].as_array().unwrap().is_empty(), usable, "{r}");
                assert_eq!(r["staleKept"], usize::from(offline && stale && fallback), "{r}");
                assert_eq!(x.status(), usable);
                assert_eq!(x.s.media.smart_availability.exists(&dir, &photo), usable);
                assert_eq!(x.offline_source().is_ok(), usable);
            }
        }
    }
}

#[test]
fn damaged_candidates_fall_back_in_every_layout() {
    for decode_failure in [false, true] {
        for good_at in 1..4 {
            let mut x = Lib::new(&format!("fallback-{decode_failure}-{good_at}"), true);
            let photo = x.photo();
            let dir = x.smart_dir();
            let name = crate::smart::file_name(&photo);
            let paths = [dir.join(&name[..2]).join(&name), dir.join(&name), old_path(&dir, &photo, false), old_path(&dir, &photo, true)];
            let info = SourceInfo { raw: true, ..Default::default() };
            for path in &paths[..good_at] {
                let mut bytes = write_proxy(path, Some(&info), false);
                if decode_failure {
                    let (_, end, head) = header(&bytes);
                    let tail = bytes.len() - head["tail"].as_u64().unwrap() as usize;
                    bytes[end + 3..tail - 2].fill(0);
                } else {
                    bytes.truncate(10);
                }
                std::fs::write(path, bytes).unwrap();
            }
            write_proxy(&paths[good_at], Some(&info), false);
            std::fs::remove_file(&x.file).unwrap();
            assert!(x.status());
            assert!(x.s.media.smart_availability.exists(&dir, &photo));
            let source = x.offline_source().unwrap();
            assert!(source.from_proxy && source.info.unwrap().raw);
            assert!((source.image.data[0][0] - 0.2).abs() < 0.02);
        }
    }
}

#[test]
fn malformed_declared_facts_cannot_pass_status_build_or_loading() {
    let cases = [
        (Value::Null, vec![]),
        (json!([]), vec![0]),
        (json!([{"kind": 255, "w": 1, "h": 1, "len": 1}]), vec![0]),
        (json!([{"kind": 0, "w": 0, "h": 1, "len": 0}]), vec![]),
        (json!([{"kind": 0, "w": 2, "h": 2, "len": 1}]), vec![0]),
        (json!([{"kind": 0, "w": usize::MAX, "h": 2, "len": 1}]), vec![0]),
        (json!([{"kind": 0, "w": 2, "h": 2, "len": 4}]), vec![0; 3]),
    ];
    for (i, (mattes, planes)) in cases.into_iter().enumerate() {
        let mut x = Lib::new(&format!("malformed-tail-{i}"), true);
        let photo = x.photo();
        let path = old_path(&x.smart_dir(), &photo, i % 2 == 0);
        let bytes = write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false);
        let (_, end, mut head) = header(&bytes);
        let tail = bytes.len() - head["tail"].as_u64().unwrap() as usize;
        let mut facts: Value = serde_json::from_slice(&bytes[tail + 4..]).unwrap();
        if mattes.is_null() {
            facts["as_shot_temp"] = Value::Null;
        } else {
            facts["mattes"] = mattes;
        }
        let facts = serde_json::to_vec(&facts).unwrap();
        head["tail"] = json!(4 + facts.len() + planes.len());
        let mut broken = format!("LCSP1\n{head}\n").into_bytes();
        broken.extend_from_slice(&bytes[end + 1..tail]);
        broken.extend_from_slice(&(facts.len() as u32).to_le_bytes());
        broken.extend(facts);
        broken.extend(planes);
        std::fs::write(&path, &broken).unwrap();
        assert!(crate::smart::decode(&broken).is_err(), "malformed tail{i}");
        assert!(crate::smart::is_valid(&path), "JPEG framing alone cannot validate the tail");
        assert!(crate::smart::PreviewPath::new(&x.smart_dir(), &photo).needs_refresh(|_| false), "the opening scan must repair malformed facts");
        std::fs::remove_file(&x.file).unwrap();
        assert!(!x.status(), "malformed tail{i}");
        assert!(!x.s.media.smart_availability.exists(&x.smart_dir(), &photo));
        assert!(x.offline_source().is_err());
        assert_eq!(x.build()["built"], 0);
        assert_eq!(std::fs::read(&path).unwrap(), broken);
    }
}

#[test]
fn discard_leaves_a_legacy_sensor_for_offline_undo() {
    for pre_facts in [false, true] {
        let mut x = Lib::new(&format!("discard-undo-{pre_facts}"), true);
        let path = old_path(&x.smart_dir(), &x.photo(), true);
        let bytes = if pre_facts {
            write_pre_facts_proxy(&path, Some(2))
        } else {
            write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false)
        };
        std::fs::remove_file(&x.file).unwrap();
        x.set_preview(true, true);
        x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "discard": true})).unwrap();
        x.s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        let source = x.offline_source().unwrap();
        assert!(source.from_proxy);
        if pre_facts {
            assert!(source.info.is_none());
        } else {
            assert!(source.info.unwrap().raw);
        }
    }
}

#[test]
fn discard_removes_a_cut_off_pre_facts_proxy_instead_of_keeping_it_for_undo() {
    for cut in [None, Some("header"), Some("jpeg")] {
        let mut x = Lib::new(&format!("discard-cut-{}", cut.unwrap_or("none")), false);
        let path = old_path(&x.smart_dir(), &x.photo(), true);
        let mut bytes = write_pre_facts_proxy(&path, Some(2));
        if let Some(cut) = cut {
            let end = if cut == "header" { header(&bytes).1 + 1 } else { bytes.len() - 8 };
            bytes.truncate(end);
            std::fs::write(&path, &bytes).unwrap();
        }
        std::fs::remove_file(&x.file).unwrap();
        x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "discard": true})).unwrap();
        assert_eq!(path.exists(), cut.is_none(), "a complete legacy proxy stays for Undo; a cut-off one is damage");
    }
}

#[test]
fn promotion_replaces_a_pre_facts_proxy_before_its_pixels_can_be_read_as_sensor() {
    for (n, command) in ["library.recheckPreviewOnly", "photo.reload"].into_iter().enumerate() {
        let mut x = Lib::new(&format!("promote-pre-facts-{n}"), false);
        let dir = x.smart_dir();
        let legacy = old_path(&dir, &x.photo(), true);
        let bytes = write_pre_facts_proxy(&legacy, Some(2));
        let params = json!({"ids": [x.id.0], "all": true});

        // A sensor read that fails leaves the photo preview-only, so the old file is never adopted.
        let loader = x.s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
        let refused = x.s.execute(command, &params).unwrap();
        assert!(refused.to_string().contains("sensor read interrupted"), "{refused}");
        assert!(x.photo().preview_only.is_some());
        x.s.media.file_loader = loader;

        x.s.execute(command, &params).unwrap();
        let promoted = x.photo();
        assert!(promoted.develops_raw());
        assert!(crate::smart::sharded_file_path(&dir, &promoted).exists(), "a verified sensor proxy replaces the ambiguous file");
        std::fs::remove_file(&x.file).unwrap();
        assert!(x.status());
        let source = x.offline_source().unwrap();
        assert!(source.from_proxy && source.info.unwrap().raw, "the stored sensor facts, not the catalog's, describe the pixels");
        assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
    }
}

#[test]
fn relink_holds_a_pre_facts_proxy_until_reload_replaces_it() {
    let mut x = Lib::new("relink-promotes", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    let moved = x.dir.join("moved.dng");
    std::fs::rename(&x.file, &moved).unwrap();

    // Relink never decodes the raw for a replacement (#7189): the photo is relinked but stays preview-only
    // (with its old stamp), so the old file is never adopted.
    let before = x.photo();
    let held = x.s.execute("photo.relink", &json!({"id": x.id.0, "path": moved.to_string_lossy()})).unwrap();
    assert!(held["warnings"][0].as_str().unwrap().contains("Reload"), "{held}");
    let relinked = x.photo();
    assert_eq!(relinked.source, lightcraft_catalog::Source::File { path: moved.to_string_lossy().into() });
    assert_eq!((&relinked.preview_only, &relinked.preview_checked), (&before.preview_only, &before.preview_checked));
    assert!(!crate::smart::sharded_file_path(&dir, &before).exists());

    // A sensor read that fails in Reload holds it again; the next Reload replaces the file and promotes.
    let reload = json!({"ids": [x.id.0]});
    let loader = x.s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
    let held = x.s.execute("photo.reload", &reload).unwrap();
    assert!(held.to_string().contains("sensor read interrupted"), "{held}");
    assert!(!x.photo().develops_raw());
    x.s.media.file_loader = loader;

    let done = x.s.execute("photo.reload", &reload).unwrap();
    assert!(!done.to_string().contains("warnings"), "{done}");
    let promoted = x.photo();
    assert!(promoted.develops_raw());
    assert!(crate::smart::sharded_file_path(&dir, &promoted).exists(), "a verified sensor proxy replaces the ambiguous file");
    std::fs::remove_file(&moved).unwrap();
    let source = x.offline_source().unwrap();
    assert!(source.from_proxy && source.info.unwrap().raw, "the stored sensor facts, not the catalog's, describe the pixels");
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

#[test]
fn the_opening_scan_runs_again_for_folders_checked_at_the_previous_layout() {
    for online in [true, false] {
        let mut x = Lib::new(&format!("layout-rescan-{online}"), true);
        let dir = x.smart_dir();
        let legacy = old_path(&dir, &x.photo(), true);
        let bytes = write_pre_facts_proxy(&legacy, Some(2));
        crate::smart::mark_look_checked(&dir).unwrap();
        std::fs::write(dir.join("source-version"), format!("{} 1\n", crate::smart::SOURCE_VERSION)).unwrap();
        assert!(crate::smart::look_checked(&dir) && !crate::smart::source_checked(&dir));
        if !online {
            std::fs::remove_file(&x.file).unwrap();
        }

        crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
        let current = crate::smart::sharded_file_path(&dir, &x.photo());
        assert_eq!(current.exists(), online, "an online original is read to replace the facts-less file; an offline one keeps it");
        if online {
            assert!(crate::smart::load(&current).unwrap().info.unwrap().raw);
        } else {
            assert!(x.offline_source().unwrap().from_proxy);
        }
        assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
        assert!(crate::smart::source_checked(&dir));
        assert!(crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).is_none(), "once per layout");
    }
}

#[test]
fn relink_does_not_wait_for_a_disconnected_smart_previews_folder() {
    let mut x = Lib::new("relink-folder-away", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    let moved = x.dir.join("moved.dng");
    std::fs::rename(&x.file, &moved).unwrap();
    let params = json!({"id": x.id.0, "path": moved.to_string_lossy()});
    let disconnected = x.dir.join("disconnected");
    x.s.smart_previews_dir = Some(dir.clone());
    std::fs::rename(&dir, &disconnected).unwrap();

    let done = x.s.execute("photo.relink", &params).unwrap();
    assert!(done.get("warnings").is_none(), "{done}");
    let relinked = x.photo();
    assert_eq!(relinked.source, lightcraft_catalog::Source::File { path: moved.to_string_lossy().into() });
    assert!(relinked.develops_raw(), "a DNG has no preview-derived proxy to move, so it is promoted");
    assert!(!dir.exists(), "the missing folder is not recreated");

    std::fs::rename(&disconnected, &dir).unwrap();
    std::fs::remove_file(&moved).unwrap();
    assert!(x.offline_source().is_err(), "the facts-less file is not read as sensor pixels after the promotion");
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

#[test]
fn a_disconnected_smart_previews_folder_does_not_hold_a_dng_on_reload_and_recheck() {
    for (n, command) in ["photo.reload", "library.recheckPreviewOnly"].into_iter().enumerate() {
        let mut x = Lib::new(&format!("folder-away-{n}"), false);
        let dir = x.smart_dir();
        x.s.smart_previews_dir = Some(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::rename(&dir, x.dir.join("disconnected")).unwrap();

        let done = x.s.execute(command, &json!({"ids": [x.id.0], "all": true})).unwrap();
        assert!(done["warnings"].is_null() && done["deferred"].as_array().is_none_or(Vec::is_empty), "{done}");
        assert!(x.photo().develops_raw(), "{command}");
        assert!(!dir.exists(), "the missing folder is not recreated");
    }
}

#[test]
fn a_held_back_promotion_still_takes_the_files_other_facts_on_reload_and_recheck() {
    for (n, (command, key)) in [("photo.reload", "warnings"), ("library.recheckPreviewOnly", "deferred")].into_iter().enumerate() {
        let mut x = Lib::new(&format!("held-facts-{n}"), false);
        let dir = x.smart_dir();
        let before = x.photo();
        // The file changed on disk, and the sensor data for its replacement Smart Preview can't be read.
        let mut file = std::fs::OpenOptions::new().append(true).open(&x.file).unwrap();
        std::io::Write::write_all(&mut file, b"changed after import").unwrap();
        drop(file);
        let probe = x.s.media.file_probe.clone().unwrap();
        let mut changed = (*before).clone();
        changed.content_hash = probe(&x.file.to_string_lossy()).unwrap().content_hash;
        write_pre_facts_proxy(&old_path(&dir, &changed, true), Some(2));
        let loader = x.s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));

        let held = x.s.execute(command, &json!({"ids": [x.id.0], "all": true})).unwrap();
        assert!(held["failed"].is_null(), "a held promotion is not an unreadable file: {held}");
        assert!(held[key].to_string().contains("sensor read interrupted"), "{held}");
        assert!(!held[key].to_string().contains("recheck"), "the reason does not name another command: {held}");
        let after = x.photo();
        assert!(after.file_size != before.file_size && after.content_hash != before.content_hash, "the file's new facts are applied");
        assert_eq!((&after.preview_only, &after.preview_checked), (&before.preview_only, &before.preview_checked), "only the promotion waits");

        x.s.media.file_loader = loader;
        let done = x.s.execute(command, &json!({"ids": [x.id.0], "all": true})).unwrap();
        assert!(done[key].is_null() || done[key].as_array().is_some_and(Vec::is_empty), "{done}");
        assert!(x.photo().develops_raw(), "it is promoted once the sensor data can be read");
    }
}

/// Facts and framing stay valid; only decoding the JPEG fails.
fn undecodable(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let (_, end, head) = header(&bytes);
    let tail = bytes.len() - head["tail"].as_u64().unwrap() as usize;
    bytes[end + 3..tail - 2].fill(0);
    std::fs::write(path, &bytes).unwrap();
}

#[test]
fn promotion_replaces_an_undecodable_sensor_proxy_beside_a_pre_facts_proxy() {
    let mut x = Lib::new("promote-undecodable", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    let mut sensor = (*x.photo()).clone();
    sensor.preview_only = None;
    let current = crate::smart::sharded_file_path(&dir, &sensor);
    write_proxy(&current, Some(&SourceInfo { raw: true, ..Default::default() }), false);
    undecodable(&current);
    assert!(crate::smart::load(&current).is_err());

    x.s.execute("library.recheckPreviewOnly", &json!({"ids": [x.id.0], "all": true})).unwrap();
    assert!(x.photo().develops_raw());
    assert!(crate::smart::load(&current).unwrap().info.unwrap().raw, "the damaged sensor proxy is rebuilt before the promotion");
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

#[test]
fn a_promoted_photo_never_falls_back_to_the_ambiguous_file_when_its_replacement_is_damaged() {
    let mut x = Lib::new("promote-durable", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    x.s.execute("library.recheckPreviewOnly", &json!({"ids": [x.id.0], "all": true})).unwrap();
    let current = crate::smart::sharded_file_path(&dir, &x.photo());
    assert!(crate::smart::load(&current).is_ok());
    std::fs::remove_file(&x.file).unwrap();
    assert!(x.offline_source().unwrap().info.unwrap().raw);

    undecodable(&current);
    assert!(x.offline_source().is_err(), "preview pixels must not be read as sensor data");
    assert!(!x.status());
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

#[test]
fn a_partial_move_cannot_expose_a_promoted_photos_legacy_pixels_after_reopen() {
    let mut x = Lib::new("promote-partial-move", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    x.s.execute("library.recheckPreviewOnly", &json!({"all": true})).unwrap();
    assert!(x.photo().develops_raw());

    let elsewhere = x.dir.join("elsewhere");
    let target = crate::smart::sharded_file_path(&elsewhere, &x.photo());
    std::fs::create_dir_all(&target).unwrap();
    let result = x.s.execute("library.smartPreviewsLocation", &json!({"path": elsewhere.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!(result["handled"], 1, "{result}");
    assert_eq!(result["failed"].as_array().unwrap().len(), 1, "{result}");
    assert!(crate::smart::sharded_file_path(&dir, &x.photo()).is_file());
    assert_eq!(std::fs::read(old_path(&elsewhere, &x.photo(), false)).unwrap(), bytes);
    std::fs::remove_dir(&target).unwrap();
    // A subsequent Reload and a catalog reopen must both carry the promotion's provenance.
    x.s.execute("photo.reload", &json!({"ids": [x.id.0]})).unwrap();
    x.s.open_library(x.dir.join("library"), false).unwrap();
    std::fs::remove_file(&x.file).unwrap();
    assert!(!x.status());
    assert!(!x.s.media.smart_availability.exists(&elsewhere, &x.photo()));
    assert!(x.offline_source().is_err());
}

#[test]
fn relink_checks_the_destination_format_when_the_old_photo_was_an_orf() {
    let mut x = Lib::new("relink-from-orf", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    write_pre_facts_proxy(&legacy, Some(2));
    let source = x.photo().source.clone();
    x.s.catalog.apply(Op::Relink { id: x.id, file_name: "old.orf".into(), source, format: Some("ORF".into()), kind: None }).unwrap();
    let moved = x.dir.join("moved.dng");
    std::fs::rename(&x.file, &moved).unwrap();

    // the destination is a DNG, so the old file needs a replacement: Relink holds the photo (#7189), Reload promotes it
    let held = x.s.execute("photo.relink", &json!({"id": x.id.0, "path": moved.to_string_lossy()})).unwrap();
    assert!(held["warnings"][0].as_str().unwrap().contains("Reload"), "{held}");
    assert_eq!(x.photo().format, "DNG");
    assert!(!x.photo().develops_raw());
    x.s.execute("photo.reload", &json!({"ids": [x.id.0]})).unwrap();
    assert!(x.photo().develops_raw());
    let sensor = crate::smart::sharded_file_path(&dir, &x.photo());
    assert!(crate::smart::load(&sensor).unwrap().info.unwrap().raw);
}

#[test]
fn opening_refresh_repairs_a_preview_only_raw_without_removing_its_legacy_file() {
    let mut x = Lib::new("refresh-ambiguous", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    let bytes = write_pre_facts_proxy(&legacy, Some(2));
    let native = x.s.media.file_loader.clone().unwrap();
    x.s.media.file_loader = Some(Arc::new(move |path, edge, options| {
        let (pixels, mut facts) = native(path, edge, options)?;
        facts.raw = false;
        Ok((pixels, facts))
    }));

    crate::cmd::previews::refresh_stale_smart_previews(&mut x.s).unwrap().join().unwrap();
    let current = crate::smart::sharded_file_path(&dir, &x.photo());
    assert!(!crate::smart::load(&current).unwrap().info.unwrap().raw);
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

#[test]
fn an_existing_sensor_proxy_can_be_reused_only_in_the_current_folder() {
    let mut x = Lib::new("promote-reuse-folder", false);
    let dir = x.smart_dir();
    let mut sensor = (*x.photo()).clone();
    sensor.preview_only = None;
    let ready = crate::smart::sharded_file_path(&dir, &sensor);
    write_proxy(&ready, Some(&SourceInfo { raw: true, ..Default::default() }), true);
    let probe = crate::cmd::recheck::file_probe(&x.s).unwrap();
    let listed = crate::cmd::recheck::stale(&mut x.s, true);
    let job = crate::cmd::recheck::probe_job(&mut x.s, probe, listed);
    let elsewhere = x.dir.join("elsewhere");
    x.s.execute("library.smartPreviewsLocation", &json!({"path": elsewhere.to_string_lossy(), "existing": "leave"})).unwrap();

    let checked = job();
    assert_eq!(checked.deferred.len(), 1, "{:?}", checked.deferred);
    assert!(ready.is_file(), "the original sensor proxy remains in the retired folder");
    assert!(!crate::smart::sharded_file_path(&elsewhere, &sensor).exists());
}

#[test]
fn a_background_build_cannot_write_after_its_library_is_retired() {
    let mut x = Lib::new("build-retired", true);
    let target = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
    let native = x.s.media.file_loader.clone().unwrap();
    let (entered, receive_entered) = mpsc::channel();
    let (release, receive_release) = mpsc::channel();
    let receive_release = Mutex::new(receive_release);
    x.s.media.file_loader = Some(Arc::new(move |path, edge, options| {
        entered.send(()).unwrap();
        receive_release.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
        native(path, edge, options)
    }));
    x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "background": true})).unwrap();
    let work = x.s.preview_build.as_ref().unwrap().clone();
    receive_entered.recv_timeout(Duration::from_secs(10)).unwrap();
    x.s.open_library(x.dir.join("other-library"), false).unwrap();
    release.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while work.running() {
        assert!(Instant::now() < deadline, "the retired worker finished");
        std::thread::yield_now();
    }
    assert!(!target.exists(), "the retired worker did not write to the previous library");
}

#[test]
fn a_folder_change_fences_off_a_promotion_that_was_already_prepared() {
    let mut x = Lib::new("promote-folder-change", false);
    let dir = x.smart_dir();
    let legacy = old_path(&dir, &x.photo(), true);
    write_pre_facts_proxy(&legacy, Some(2));
    let probe = crate::cmd::recheck::file_probe(&x.s).unwrap();
    let listed = crate::cmd::recheck::stale(&mut x.s, true);
    let job = crate::cmd::recheck::probe_job(&mut x.s, probe, listed);

    let elsewhere = x.dir.join("elsewhere");
    x.s.execute("library.smartPreviewsLocation", &json!({"path": elsewhere.to_string_lossy(), "existing": "discard"})).unwrap();
    let checked = job();
    assert_eq!(checked.deferred.len(), 1, "{:?}", checked.deferred);
    let mut sensor = (*x.photo()).clone();
    sensor.preview_only = None;
    assert!(!crate::smart::sharded_file_path(&dir, &sensor).exists(), "nothing is written into the retired folder");
    assert!(!crate::smart::sharded_file_path(&elsewhere, &sensor).exists());
}

#[test]
fn a_newer_verified_reload_with_a_deferred_promotion_supersedes_an_older_reload() {
    use crate::cmd::reload;
    use std::sync::atomic::AtomicBool;

    let mut x = Lib::new("deferred-reload-ticket", false);
    let params = json!({"ids": [x.id.0]});
    let cancel = AtomicBool::new(false);
    let probe = reload::file_probe(&x.s).unwrap();
    let mut older = reload::plan(&mut x.s, &params).unwrap();
    let upgrade = reload::upgrade_job(&mut x.s, &older);
    let mut older_results = reload::probe(Some(&probe), &older, &cancel, &|_| {});
    upgrade(&mut older, &mut older_results, &cancel);
    assert!(older_results[0].is_ok());

    let legacy = old_path(&x.smart_dir(), &x.photo(), true);
    write_pre_facts_proxy(&legacy, Some(2));
    x.s.media.file_loader = Some(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
    let deferred = x.s.execute("photo.reload", &params).unwrap();
    assert!(deferred.to_string().contains("sensor read interrupted"), "{deferred}");

    let report = reload::apply(&mut x.s, older, older_results).unwrap();
    assert!(report.reloaded.is_empty());
    assert!(x.photo().preview_only.is_some());
}

#[test]
fn promotion_builds_nothing_without_a_pre_facts_proxy() {
    for command in ["library.recheckPreviewOnly", "photo.reload"] {
        let mut x = Lib::new(&format!("promote-nothing-{command}"), false);
        let dir = x.smart_dir();
        x.s.execute(command, &json!({"ids": [x.id.0], "all": true})).unwrap();
        let promoted = x.photo();
        assert!(promoted.develops_raw());
        assert!(!crate::smart::sharded_file_path(&dir, &promoted).exists());
    }
}

#[test]
fn identical_relative_white_balance_does_not_share_rendered_previews() {
    let mut x = Lib::new("render-key", true);
    let mut p = (*x.photo()).clone();
    p.source_relative_wb = Some(true);
    let sensor = Session::variant_key(&p, &p.develop, 128, 0);
    let view = x.s.view_key(&p, true);
    p.preview_only = Some("previous decoder".into());
    assert_ne!(sensor, Session::variant_key(&p, &p.develop, 128, 0));
    assert_ne!(view, x.s.view_key(&p, true));
    x.set_preview(true, false);
    assert!(x.s.quick_view_job(x.id, 128, false).unwrap().small.is_none());
}

#[test]
fn discard_preserves_every_unselected_consumer() {
    for preview_copy in [false, true] {
        for legacy in [false, true] {
            let mut x = Lib::new(&format!("discard-{preview_copy}-{legacy}"), true);
            let r = x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap();
            let copy = PhotoId(r["ids"][0].as_u64().unwrap());
            let parent = x.id;
            x.id = copy;
            x.set_preview(preview_copy, false);
            x.id = parent;
            let photo = x.photo();
            let path = if legacy { old_path(&x.smart_dir(), &photo, true) } else { crate::smart::sharded_file_path(&x.smart_dir(), &photo) };
            let bytes = write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false);
            std::fs::remove_file(&x.file).unwrap();
            x.s.execute("library.smartPreviews", &json!({"id": copy.0, "discard": true})).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "an unselected sensor consumer still needs these pixels");
            assert!(x.offline_source().unwrap().info.unwrap().raw);
            x.s.execute("library.smartPreviews", &json!({"ids": [parent.0, copy.0], "discard": true})).unwrap();
            assert!(!path.exists(), "selecting every consumer permits explicit deletion");
        }
    }
}

#[test]
fn discard_reports_unremovable_candidates_even_when_it_removes_another() {
    let mut x = Lib::new("discard-broken", true);
    let photo = x.photo();
    let dir = x.smart_dir();
    let path = crate::smart::sharded_file_path(&dir, &photo);
    write_proxy(&path, Some(&SourceInfo { raw: true, ..Default::default() }), false);
    let blocked = old_path(&dir, &photo, true);
    std::fs::create_dir(&blocked).unwrap();
    let options = json!({"id": x.id.0, "discard": true});
    let r = x.s.execute("library.smartPreviews", &options).unwrap();
    assert_eq!(r["removed"], 1);
    assert!(r["failed"][0][1].as_str().unwrap().contains(blocked.to_string_lossy().as_ref()));
    assert!(!path.exists());
    x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "discard": true, "background": true})).unwrap();
    wait_build(&x.s);
    let progress = x.s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!(progress["failed"], 1);
    assert!(progress["error"].as_str().unwrap().contains(blocked.to_string_lossy().as_ref()));
}

#[test]
fn proxy_operations_invalidate_fresh_background_availability() {
    for background in [false, true] {
        let mut x = Lib::new(&format!("cached-availability-{background}"), true);
        let photo = x.photo();
        let dir = x.smart_dir();
        let (wake, receive) = mpsc::channel();
        x.s.media.smart_availability.run_in_background(Arc::new(move || {
            let _ = wake.send(());
        }));
        let availability = x.s.media.smart_availability.clone();
        assert!(!availability.exists(&dir, &photo));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !availability.checked_missing(&dir, &photo) {
            let remaining = deadline.checked_duration_since(Instant::now()).expect("the missing proxies have been checked");
            receive.recv_timeout(remaining).unwrap();
        }
        assert!(!availability.exists(&dir, &photo));
        for discard in [false, true] {
            x.s.execute("library.smartPreviews", &json!({"id": x.id.0, "background": background, "discard": discard})).unwrap();
            wait_build(&x.s);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let exists = availability.exists(&dir, &photo);
                let checked = if discard { availability.checked_missing(&dir, &photo) } else { exists };
                if checked {
                    assert_eq!(exists, !discard);
                    break;
                }
                let remaining = deadline.checked_duration_since(Instant::now()).expect("availability changed after write/discard");
                receive.recv_timeout(remaining).unwrap();
            }
        }
    }
}

#[test]
fn an_unremovable_old_candidate_does_not_block_an_interpretation_edit() {
    let mut x = Lib::new("unremovable-candidate", true);
    let dir = x.smart_dir();
    let photo = x.photo();
    let sensor = crate::smart::sharded_file_path(&dir, &photo);
    let sensor_bytes = write_proxy(&sensor, Some(&SourceInfo { raw: true, ..Default::default() }), false);
    let flat = dir.join(crate::smart::file_name(&photo));
    std::fs::create_dir_all(&flat).unwrap();
    assert!(std::fs::remove_file(&flat).is_err(), "this candidate cannot be invalidated as a file");
    let mut preview = (*photo).clone();
    preview.preview_only = Some("previous decoder".into());
    let preview = crate::smart::sharded_file_path(&dir, &preview);
    let preview_bytes = write_proxy(&preview, Some(&Default::default()), false);
    std::fs::remove_file(&x.file).unwrap();
    x.set_preview(true, true);
    assert!(x.photo().preview_only.is_some(), "classification edits do not depend on deleting proxy files");
    assert!(!x.offline_source().unwrap().info.unwrap().raw);
    x.s.execute("edit.undo", &json!({})).unwrap();
    assert!(x.offline_source().unwrap().info.unwrap().raw);
    assert_eq!(std::fs::read(&sensor).unwrap(), sensor_bytes);
    assert_eq!(std::fs::read(&preview).unwrap(), preview_bytes);
    assert!(flat.is_dir());
}

fn assert_deferred_orf_upgrades(x: &mut Lib, original: &[u8]) {
    let mut sensor = (*x.photo()).clone();
    sensor.preview_only = None;
    let destination = crate::smart::sharded_file_path(&x.smart_dir(), &sensor);
    let recheck = |x: &mut Lib| {
        let result = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
        assert!(result["cleared"].as_array().unwrap().is_empty());
        assert_eq!(result["deferred"][0][0], x.id.0, "{result}");
        assert!(!destination.exists(), "a failed recheck must not publish sensor pixels");
        assert!(x.photo().preview_only_stale() && x.status(), "the previous offline edit remains usable for a retry");
        result["deferred"][0][1].as_str().unwrap().to_owned()
    };
    let dir = x.smart_dir();
    let disconnected = x.dir.join("disconnected");
    x.s.smart_previews_dir = Some(dir.clone());
    std::fs::rename(&dir, &disconnected).unwrap();
    let pending = x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(pending["deferred"][0][0], x.id.0);
    assert!(x.photo().preview_only_stale() && !dir.exists());
    std::fs::rename(&disconnected, &dir).unwrap();
    x.s.smart_previews_dir = None;
    assert!(x.status());

    let loader = x.s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
    assert!(recheck(x).contains("sensor read interrupted"));
    x.s.media.file_loader = loader;

    // Replace the source after the probe chose a key, keeping the same byte count.
    let mut replacement = original.to_vec();
    replacement[0] ^= 1;
    let probe = x.s.media.file_probe.clone().unwrap();
    let first = probe.clone();
    x.s.media.file_probe = Some(Arc::new(move |path| {
        let info = first(path)?;
        std::fs::write(path, &replacement).unwrap();
        Ok(info)
    }));
    assert!(recheck(x).contains("original changed"));
    x.s.media.file_probe = Some(probe);
    std::fs::write(&x.file, original).unwrap();

    // On Windows the read guard prevents this rename. On Unix verify the stamp after decoding.
    #[cfg(unix)]
    {
        let loader = x.s.media.file_loader.clone().unwrap();
        let decode = loader.clone();
        let swapped = x.dir.join("swapped.orf");
        std::fs::write(&swapped, b"another original").unwrap();
        x.s.media.file_loader = Some(Arc::new(move |path, edge, options| {
            std::fs::rename(&swapped, path).unwrap();
            decode(path, edge, options)
        }));
        assert!(recheck(x).contains("original changed"));
        x.s.media.file_loader = Some(loader);
        std::fs::write(&x.file, original).unwrap();
    }
}

#[test]
fn orf_decoder_upgrades_keep_edits_and_require_explicit_rechecking_of_current_stamps() {
    use crate::media::ProbeInfo;
    use std::sync::atomic::{AtomicBool, Ordering};
    for (case, command, auto) in [
        ("reload", "photo.reload", false),
        ("manual-recheck", "library.recheckPreviewOnly", false),
        ("stale-version", "library.recheckPreviewOnly", true),
    ] {
        let mut x = Lib::new(&format!("orf-upgrade-{case}"), false);
        let file = x.dir.join("source.orf");
        std::fs::rename(&x.file, &file).unwrap();
        x.file = file;
        x.s.catalog
            .apply(Op::Relink {
                id: x.id,
                file_name: "source.orf".into(),
                source: lightcraft_catalog::Source::File { path: x.file.to_string_lossy().into() },
                format: Some("ORF".into()),
                kind: None,
            })
            .unwrap();
        x.set_preview(true, false);
        let original = std::fs::read(&x.file).unwrap();
        let photo = x.photo();
        let (width, height, size, hash) = (photo.width, photo.height, photo.file_size, photo.content_hash.clone());
        let supported = Arc::new(AtomicBool::new(false));
        let current = supported.clone();
        x.s.media.file_probe = Some(Arc::new(move |path| {
            std::fs::read(path).map_err(|e| e.to_string())?;
            Ok(ProbeInfo {
                width,
                height,
                file_size: size,
                content_hash: hash.clone(),
                format: "ORF".into(),
                kind: lightcraft_catalog::MediaKind::Raw,
                preview_only: (!current.load(Ordering::SeqCst)).then(|| "previous decoder".into()),
                ..Default::default()
            })
        }));
        let current = supported.clone();
        x.s.media.file_loader = Some(Arc::new(move |path, _, _| {
            std::fs::read(path).map_err(|e| e.to_string())?;
            let raw = current.load(Ordering::SeqCst);
            Ok((Rgb32f::filled(width as usize, height as usize, if raw { [0.2; 3] } else { [0.7; 3] }), SourceInfo { raw, ..Default::default() }))
        }));
        x.s.execute("develop.set", &json!({"id": x.id.0, "control": "light.exposure", "value": 0.4})).unwrap();
        let r = x.s.execute("photo.virtualCopy", &json!({"id": x.id.0})).unwrap();
        let copy = PhotoId(r["ids"][0].as_u64().unwrap());
        if auto {
            let p = x.photo();
            x.s.apply_system(Op::SetContent {
                id: p.id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: p.content_hash.clone(),
                preview_only: p.preview_only.clone(),
                preview_checked: "0.5.0".into(),
            })
            .unwrap();
        }
        let before = x.photo();
        let dir = x.smart_dir();
        assert_eq!(x.build()["built"], 1);
        let preview = crate::smart::sharded_file_path(&dir, &before);
        let preview_bytes = std::fs::read(&preview).unwrap();
        let legacy = old_path(&dir, &before, true);
        std::fs::write(&legacy, &preview_bytes).unwrap();
        supported.store(true, Ordering::SeqCst);
        if !auto {
            assert_eq!(
                x.s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["checked"],
                0,
                "a probe by the current decoder needs no automatic recheck"
            );
            assert!(x.photo().preview_only.is_some());
        }
        let params = if auto { json!({}) } else { json!({"ids": [x.id.0], "all": true}) };
        if auto {
            assert_deferred_orf_upgrades(&mut x, &original);
        }
        x.s.execute(command, &params).unwrap();
        let after = x.photo();
        assert!(after.develops_raw());
        assert_eq!(after.develop, before.develop);
        assert_eq!(after.meta, before.meta);
        assert_eq!(crate::media::content_key(&after), crate::media::content_key(&before));
        let sensor = crate::smart::sharded_file_path(&dir, &after);
        assert_ne!(sensor, preview);
        assert_eq!(sensor, crate::smart::sharded_file_path(&dir, x.s.catalog.photo(copy).unwrap()));
        std::fs::remove_file(&x.file).unwrap();
        if command == "library.recheckPreviewOnly" {
            assert!(x.offline_source().unwrap().info.unwrap().raw, "recheck must retain offline access through a sensor proxy");
            std::fs::remove_file(&sensor).unwrap();
        }
        assert!(x.offline_source().is_err(), "preview pixels cannot satisfy the new sensor interpretation");
        assert_eq!(x.build()["built"], 0);
        std::fs::write(&x.file, &original).unwrap();
        assert_eq!(x.s.execute("library.smartPreviews", &json!({"ids": [x.id.0, copy.0]})).unwrap()["built"], 2);
        std::fs::remove_file(&x.file).unwrap();
        assert!(x.offline_source().unwrap().info.unwrap().raw);
        assert_eq!(std::fs::read(&preview).unwrap(), preview_bytes);
        assert_eq!(std::fs::read(&legacy).unwrap(), preview_bytes);
        if command == "photo.reload" {
            x.s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(crate::smart::sharded_file_path(&dir, &x.photo()), preview);
            assert!(!x.offline_source().unwrap().info.unwrap().raw, "Undo retains its preview identity");
            x.s.execute("edit.redo", &json!({})).unwrap();
            assert!(x.offline_source().unwrap().info.unwrap().raw);
        }
    }
}

#[test]
fn retention_keeps_the_other_interpretation_without_loading_it() {
    for sensor in [true, false] {
        let mut x = Lib::new(&format!("retained-{sensor}"), sensor);
        let retained = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
        write_proxy(&retained, Some(&SourceInfo { raw: sensor, ..Default::default() }), false);
        x.set_preview(sensor, false);
        assert_eq!(crate::smart::file_path(&x.smart_dir(), &x.photo()), retained);
        assert!(!x.status());
    }
}

#[test]
fn status_job_names_its_invalid_command() {
    let x = Lib::new("invalid-status-id", true);
    let error = crate::cmd::previews::smart_status_job(&x.s, &json!({"id": "invalid"})).err().unwrap();
    assert!(error.to_string().contains("photo.smartPreview"));
}

/// Issue #7189: a current Smart Preview built from a raw's embedded preview (decoder facts, preview interpretation)
/// fits only while the photo stays preview-only. Every promotion builds the sensor one first, as for an old
/// file without facts, and a failed build leaves the photo as it was. A photo without a content hash (added
/// headers-only) keeps its Smart Preview under its file's path and size, and it is replaced too. Relink: see the next test.
#[test]
fn promotion_replaces_a_current_preview_smart_preview_on_reload_and_recheck() {
    for (n, command) in ["photo.reload", "library.recheckPreviewOnly"].into_iter().enumerate() {
        for (current, hashless) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut x = Lib::new(&format!("promote-current-{n}-{current}-{hashless}"), false);
            if hashless {
                x.make_header_probed();
            }
            let dir = x.smart_dir();
            let before = x.photo();
            let preview = if current { crate::smart::sharded_file_path(&dir, &before) } else { old_path(&dir, &before, true) };
            let bytes = if current {
                // as built from the embedded preview while the photo is preview-only
                let bytes = write_proxy(&preview, Some(&SourceInfo { raw: false, ..Default::default() }), false);
                assert!(x.status(), "the preview-only photo has a fitting Smart Preview");
                bytes
            } else {
                write_pre_facts_proxy(&preview, Some(2))
            };
            let fitted = x.status();
            let params = json!({"ids": [x.id.0], "all": true});

            let loader = x.s.media.file_loader.replace(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
            let held = x.s.execute(command, &params).unwrap();
            assert!(held.to_string().contains("sensor read interrupted"), "{command}: {held}");
            let after = x.photo();
            assert_eq!((&after.preview_only, &after.preview_checked), (&before.preview_only, &before.preview_checked), "{command}");
            assert_eq!(x.status(), fitted, "{command}: the photo keeps its Smart Preview as it was");
            x.s.media.file_loader = loader;

            x.s.execute(command, &params).unwrap();
            let promoted = x.photo();
            assert!(promoted.develops_raw(), "{command}");
            std::fs::remove_file(&x.file).unwrap();
            assert!(x.status(), "{command} current={current} hashless={hashless}: the promoted photo has a fitting Smart Preview");
            let source = x.offline_source().unwrap();
            assert!(source.from_proxy && source.info.unwrap().raw, "{command}: the sensor's pixels, not the embedded preview's");
            assert_eq!(std::fs::read(&preview).unwrap(), bytes, "{command}: the old file stays for Undo");
        }
    }
}

/// Issue #7189: Relink runs on the desktop app's UI thread, so it never decodes a raw to replace a Smart Preview.
/// A photo whose current or old Smart Preview the sensor can't use is relinked but held preview-only with it and a
/// warning; Reload then builds the sensor's Smart Preview and promotes it. Without one, Relink promotes at once.
#[test]
fn relink_holds_a_promotion_whose_smart_preview_needs_a_raw_decode() {
    for proxy in [Some(true), Some(false), None] {
        let mut x = Lib::new(&format!("relink-hold-{proxy:?}"), false);
        let dir = x.smart_dir();
        let before = x.photo();
        let preview = match proxy {
            Some(true) => {
                let path = crate::smart::sharded_file_path(&dir, &before);
                write_proxy(&path, Some(&SourceInfo { raw: false, ..Default::default() }), false);
                Some(path)
            }
            Some(false) => {
                let path = old_path(&dir, &before, true);
                write_pre_facts_proxy(&path, Some(2));
                Some(path)
            }
            None => None,
        };
        let bytes = preview.as_ref().map(|p| std::fs::read(p).unwrap());
        let fitted = x.status();
        let original = x.file.clone();
        let moved = x.dir.join("moved.dng");
        std::fs::rename(&x.file, &moved).unwrap();
        x.file = moved;
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = reads.clone();
        let loader = x.s.media.file_loader.replace(Arc::new(move |_, _, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("Relink decoded the raw".into())
        }));
        let r = x.s.execute("photo.relink", &json!({"id": x.id.0, "path": x.file.to_string_lossy()})).unwrap();
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "{proxy:?}: Relink reads no raw for a build: {r}");
        let relinked = x.photo();
        assert_eq!(relinked.source, lightcraft_catalog::Source::File { path: x.file.to_string_lossy().into() }, "{proxy:?}");
        if proxy.is_none() {
            assert!(relinked.develops_raw(), "{proxy:?}: nothing to replace, promoted at once: {r}");
            assert!(r.get("warnings").is_none(), "{r}");
            continue;
        }
        assert!(r["warnings"][0].as_str().unwrap().contains("Reload"), "{proxy:?}: {r}");
        assert_eq!((&relinked.preview_only, &relinked.preview_checked), (&before.preview_only, &before.preview_checked), "{proxy:?}");
        assert_eq!(x.status(), fitted, "{proxy:?}: the held photo keeps its Smart Preview as it was");

        x.s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(x.photo().source, lightcraft_catalog::Source::File { path: original.to_string_lossy().into() }, "{proxy:?}");
        assert_eq!(x.photo().preview_only, before.preview_only, "{proxy:?}");
        assert_eq!(x.status(), fitted, "{proxy:?}: undo keeps the Smart Preview");
        x.s.execute("edit.redo", &json!({})).unwrap();
        assert!(!x.photo().develops_raw(), "{proxy:?}");

        x.s.media.file_loader = loader;
        x.s.execute("photo.reload", &json!({"ids": [x.id.0]})).unwrap();
        assert!(x.photo().develops_raw(), "{proxy:?}: Reload promotes the held photo");
        std::fs::remove_file(&x.file).unwrap();
        assert!(x.status(), "{proxy:?}: the promoted photo has a fitting Smart Preview");
        let source = x.offline_source().unwrap();
        assert!(source.from_proxy && source.info.unwrap().raw, "{proxy:?}: the sensor's pixels, not the embedded preview's");
        assert_eq!(preview.map(|p| std::fs::read(p).unwrap()), bytes, "{proxy:?}: the old file stays for Undo");
    }
}

/// Issue #7189: a Reload stopped while the replacement is decoded writes nothing and leaves the photo preview-only.
#[test]
fn a_reload_stopped_during_the_replacement_decode_keeps_the_photo_preview_only() {
    use crate::cmd::reload;
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut x = Lib::new("stopped-replacement", false);
    let legacy = old_path(&x.smart_dir(), &x.photo(), true);
    write_pre_facts_proxy(&legacy, Some(2));
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let decode = x.s.media.file_loader.clone().unwrap();
    // the user stops the Reload while the raw is being decoded; the decode itself still finishes
    x.s.media.file_loader = Some(Arc::new(move |path, edge, raw| {
        stop.store(true, Ordering::Relaxed);
        decode(path, edge, raw)
    }));
    let params = json!({"ids": [x.id.0]});
    let probe = reload::file_probe(&x.s).unwrap();
    let mut items = reload::plan(&mut x.s, &params).unwrap();
    let upgrade = reload::upgrade_job(&mut x.s, &items);
    let mut results = reload::probe(Some(&probe), &items, &AtomicBool::new(false), &|_| {});
    upgrade(&mut items, &mut results, &cancel);
    assert!(cancel.load(Ordering::Relaxed), "the replacement was decoded");
    let report = reload::apply(&mut x.s, items, results).unwrap();
    assert!(!report.warnings.is_empty(), "{report:?}");
    assert!(x.photo().preview_only.is_some());
    let mut sensor = (*x.photo()).clone();
    sensor.preview_only = None;
    assert!(!crate::smart::sharded_file_path(&x.smart_dir(), &sensor).exists(), "a stopped replacement is not written");
}

/// Issue #7189: Relink asks about the identity the photo has after it, so a Smart Preview of the file it leaves is
/// no reason to hold the promotion, and the next Reload would find nothing to replace either.
#[test]
fn relink_to_other_content_is_not_held_by_the_old_contents_smart_preview() {
    for hashless in [false, true] {
        let mut x = Lib::new(&format!("relink-other-content-{hashless}"), false);
        if hashless {
            x.make_header_probed();
        }
        let old = crate::smart::sharded_file_path(&x.smart_dir(), &x.photo());
        let old_bytes = write_proxy(&old, Some(&SourceInfo { raw: false, ..Default::default() }), false);
        assert!(x.status(), "the preview-only photo has a fitting Smart Preview");
        let target = x.dir.join("other.dng");
        std::fs::write(&target, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata { iso: Some(200), ..Default::default() }))
            .unwrap();

        let relinked = x.s.execute("photo.relink", &json!({"id": x.id.0, "path": target.to_string_lossy()})).unwrap();
        assert!(relinked.get("warnings").is_none(), "{relinked}");
        assert!(x.photo().develops_raw());
        assert_eq!(std::fs::read(&old).unwrap(), old_bytes, "the old file stays for Undo");
    }
}

/// Issue #7189: a promotion is committed only on the promotion step's evidence for that photo in the folder still
/// active: a virtual copy made while the file was read, and every photo once the Smart Previews folder changed,
/// stay preview-only until the next Reload.
#[test]
fn reload_promotes_only_photos_its_check_covers_in_the_active_folder() {
    use crate::cmd::reload;
    use std::sync::atomic::AtomicBool;

    for case in ["copy", "folder"] {
        let mut x = Lib::new(&format!("promotion-evidence-{case}"), false);
        let legacy = old_path(&x.smart_dir(), &x.photo(), true);
        write_pre_facts_proxy(&legacy, Some(2));
        if case == "copy" {
            // the original's replacement fails, so the original is held
            x.s.media.file_loader = Some(Arc::new(|_, _, _| Err("sensor read interrupted".into())));
        }
        let cancel = AtomicBool::new(false);
        let probe = reload::file_probe(&x.s).unwrap();
        let mut items = reload::plan(&mut x.s, &json!({"ids": [x.id.0]})).unwrap();
        let upgrade = reload::upgrade_job(&mut x.s, &items);
        let mut results = reload::probe(Some(&probe), &items, &cancel, &|_| {});
        upgrade(&mut items, &mut results, &cancel);
        let mut ids = vec![x.id];
        if case == "copy" {
            let made = x.s.execute("photo.virtualCopy", &json!({"ids": [x.id.0]})).unwrap();
            ids.push(PhotoId(made["ids"][0].as_u64().unwrap()));
        } else {
            let elsewhere = x.dir.join("elsewhere");
            x.s.execute("library.smartPreviewsLocation", &json!({"path": elsewhere.to_string_lossy(), "existing": "leave"})).unwrap();
        }
        let report = reload::apply(&mut x.s, items, results).unwrap();
        assert!(!report.warnings.is_empty(), "{case}: {report:?}");
        for id in ids {
            assert!(x.s.catalog.photo(id).unwrap().preview_only.is_some(), "{case}: {id:?} stays preview-only");
        }
    }
}
