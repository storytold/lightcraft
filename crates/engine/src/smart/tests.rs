use super::*;

/// A copy that fails part way (a full disk) leaves no partial proxy at the new key, which a
/// later carry-over would take for a finished one (review of #1735).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_failed_copy_leaves_no_partial_proxy() {
    let dir = temp("copy-fault");
    let (from, to) = (dir.join("old.lcsp"), dir.join("new.lcsp"));
    let image = lightcraft_scenes::demo_library()[0].render(64, 40);
    let bytes = encode(&image, None).unwrap();
    std::fs::write(&from, &bytes).unwrap();
    {
        let _fault = lightcraft_catalog::safe_file::fail_writes_after(3);
        assert!(copy_proxy(&from, &to).is_err());
    }
    assert!(!to.exists(), "nothing at the new key");
    copy_proxy(&from, &to).unwrap();
    assert_eq!(std::fs::read(&to).unwrap(), bytes);
    assert!(is_valid(&to));
    let _ = std::fs::remove_dir_all(dir);
}

/// A smart preview of ours that is not complete: [`MAGIC`] then `rest`.
fn ours(rest: &[u8]) -> Vec<u8> {
    [MAGIC, rest].concat()
}

/// The file name of a flat smart preview: 32 times the hex digit `d`, then `.lcsp`.
fn flat(d: char) -> String {
    format!("{}.lcsp", d.to_string().repeat(32))
}

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-smart-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A Unix socket at `at`. It is bound in a short folder and renamed into place (a rename keeps it a
/// socket), as a bound path is limited to about 100 bytes (104 on macOS), which the test folders under
/// a per-user temp folder exceed. A rename can't leave its file system: when `at` is on another one
/// than `/tmp` (or `/tmp` can't be used), the socket is bound at `at` itself, as it was before.
#[cfg(unix)]
fn bind_socket(at: &Path) -> std::os::unix::net::UnixListener {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let short = Path::new("/tmp").join(format!("lc-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let bound = short.join("s");
    let placed = std::fs::create_dir_all(&short)
        .and_then(|()| std::os::unix::net::UnixListener::bind(&bound))
        .and_then(|listener| std::fs::rename(&bound, at).map(|()| listener));
    let _ = std::fs::remove_file(&bound);
    let _ = std::fs::remove_dir(&short);
    placed.unwrap_or_else(|_| std::os::unix::net::UnixListener::bind(at).unwrap())
}

#[test]
fn writable_check_does_not_create_missing_parents() {
    let base = temp("writable");
    assert!(check_writable(&base.join("new")).is_ok(), "one missing level is created");
    assert!(base.join("new").is_dir());
    let err = check_writable(&base.join("gone/deeper")).unwrap_err();
    assert!(err.contains("not available"), "{err}");
    assert!(!base.join("gone").exists(), "no fallback onto the current drive");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn writable_probe_never_writes_through_a_planted_link() {
    let base = temp("probe-link");
    std::fs::create_dir_all(&base).unwrap();
    let victim = base.join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    let probe = base.join(format!(".lightcraft-write-test-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &probe).unwrap();
    assert!(check_writable(&base).is_ok());
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    assert!(std::fs::symlink_metadata(&probe).unwrap().file_type().is_symlink(), "the link is not ours: it stays");
    let _ = std::fs::remove_dir_all(&base);
}

/// A file under the first probe name (someone's, or a probe a crash left) is never written or
/// removed: the next name is probed, and only that probe goes.
#[test]
fn writable_probe_never_removes_a_file_it_did_not_create() {
    let base = temp("probe-taken");
    let taken = base.join(format!(".lightcraft-write-test-{}", std::process::id()));
    std::fs::write(&taken, b"theirs").unwrap();
    assert!(check_writable(&base).is_ok());
    assert_eq!(std::fs::read(&taken).unwrap(), b"theirs");
    let left: Vec<_> = std::fs::read_dir(&base).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(left, vec![taken], "only the probe created by the check is removed");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn migrate_moves_leaves_or_discards() {
    let base = temp("migrate");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join(flat('1')), ours(b"one")).unwrap();
    std::fs::write(a.join("note.txt"), b"keep").unwrap();
    assert_eq!(stats(&a), (1, 9));
    assert_eq!(migrate(&a, &b, Existing::Leave).0, 0);
    assert_eq!(stats(&a).0, 1);
    assert_eq!(migrate(&a, &b, Existing::Move).0, 1);
    assert_eq!((stats(&a).0, stats(&b).0), (0, 1));
    assert!(a.join("note.txt").exists(), "only smart previews are touched");
    assert_eq!(migrate(&b, &a, Existing::Discard).0, 1);
    assert_eq!(stats(&b).0, 0);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn sharded_and_legacy_proxies_are_counted_and_moved() {
    let base = temp("shards");
    let from = base.join("from");
    let to = base.join("to");
    std::fs::create_dir_all(from.join("a1")).unwrap();
    std::fs::create_dir(&to).unwrap();
    let old = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2.lcsp";
    let new = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    std::fs::write(from.join(old), ours(b"legacy")).unwrap();
    std::fs::write(from.join("a1").join(new), ours(b"sharded")).unwrap();
    std::fs::write(from.join("a1").join("notes.txt"), b"user file").unwrap();
    std::fs::write(from.join("notes.lcsp.txt"), b"keep").unwrap();
    // not the name of a preview: not counted, never moved
    std::fs::write(from.join("notes.lcsp"), ours(b"keep")).unwrap();
    assert_eq!(stats(&from), (2, 25));
    let (moved, failed) = migrate(&from, &to, Existing::Move);
    assert_eq!((moved, failed), (2, Vec::<String>::new()));
    assert_eq!(stats(&from), (0, 0));
    assert_eq!(stats(&to), (2, 25));
    assert_eq!(std::fs::read(to.join("b2").join(old)).unwrap(), ours(b"legacy"));
    assert_eq!(std::fs::read(to.join("a1").join(new)).unwrap(), ours(b"sharded"));
    assert!(from.join("a1").join("notes.txt").exists());
    assert_eq!(std::fs::read(from.join("notes.lcsp")).unwrap(), ours(b"keep"));
    let _ = std::fs::remove_dir_all(&base);
}

/// The new folder is the old one under a name no identity test is asked about (here `sub/..`; a share
/// under another host name or a second mount in practice): Move and Delete keep every preview, in
/// both layouts, valid or not, and leave nothing renamed aside (issue #6896).
#[test]
fn migrate_to_the_same_folder_by_another_name_keeps_every_preview() {
    let base = temp("alias");
    let from = base.join("from");
    std::fs::create_dir_all(from.join("sub")).unwrap();
    let alias = from.join("sub").join("..");
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let good = encode(&img, None).unwrap();
    let files = [
        (from.join("a1").join("a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp"), good.clone()),
        (from.join("c3").join("c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3.lcsp"), ours(b"cut short")),
        (from.join("b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2.lcsp"), good.clone()),
    ];
    for what in [Existing::Discard, Existing::Move] {
        for (path, bytes) in &files {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let before = stats(&from);
        let (done, failed) = migrate(&from, &alias, what);
        assert!(failed.is_empty(), "{what:?}: {failed:?}");
        // only a legacy preview filed into its shard has left its place, and only that is counted
        let left = files.iter().filter(|(path, _)| !path.exists()).count();
        assert_eq!(done, left, "{what:?}: a preview still in place is not counted as moved or deleted");
        assert_eq!(stats(&from), before, "{what:?}: every preview is still in the folder");
        let (_, aside) = scan(&from);
        assert!(aside.is_empty(), "{what:?}: nothing left aside: {aside:?}");
        // sharded previews stay where they are, byte for byte
        for (path, bytes) in &files[..2] {
            assert_eq!(&std::fs::read(path).unwrap(), bytes, "{what:?}: {}", path.display());
        }
        for (path, _) in &files {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(from.join("b2").join(path.file_name().unwrap()));
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A preview a crash left renamed aside is counted, and the next change of folder puts it back
/// under its own name; a real second copy is still removed from the old folder.
#[test]
fn a_preview_left_aside_is_recovered_and_second_copies_still_go() {
    let base = temp("aside");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    std::fs::write(a.join("a1").join(format!("{name}{ASIDE}")), [MAGIC, b"kept"].concat()).unwrap();
    assert_eq!(stats(&a), (1, 10), "a preview set aside is counted");
    assert_eq!(migrate(&a, &b, Existing::Leave).0, 0);
    assert_eq!(std::fs::read(a.join("a1").join(name)).unwrap(), [MAGIC, b"kept"].concat(), "renamed back");
    assert_eq!(stats(&a).0, 1);
    // a complete copy at the destination that is a different file: the old one goes
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let good = encode(&img, None).unwrap();
    std::fs::write(a.join("a1").join(name), &good).unwrap();
    std::fs::create_dir_all(b.join("a1")).unwrap();
    std::fs::write(b.join("a1").join(name), &good).unwrap();
    assert_eq!(migrate(&a, &b, Existing::Move), (1, Vec::new()));
    assert_eq!((stats(&a).0, stats(&b).0), (0, 1));
    assert!(scan(&a).1.is_empty());
    assert_eq!(migrate(&b, &a, Existing::Discard), (1, Vec::new()), "no file at the destination: a plain delete");
    let _ = std::fs::remove_dir_all(&base);
}

/// Delete them into a separate folder whose same-named file can't be read: that is no proof of the
/// same file, so the preview is kept and the failure reported (not silently skipped).
#[cfg(unix)]
#[test]
fn an_unreadable_destination_is_reported_not_taken_for_the_same_file() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp("unreadable");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let locked = b.join(flat('1'));
    std::fs::write(&locked, b"other account").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // a socket can't be opened even by a privileged user, who reads the locked file anyway
    let socket = b.join(flat('2'));
    let _listener = bind_socket(&socket);
    // a link that loops can't even be checked: no proof that nothing is there
    std::os::unix::fs::symlink(flat('3'), b.join(flat('3'))).unwrap();
    let mut names = vec![flat('2'), flat('3')];
    // a FIFO without a writer, which a plain open waits on for ever
    if std::process::Command::new("mkfifo").arg(b.join(flat('4'))).status().is_ok_and(|s| s.success()) {
        names.push(flat('4'));
    }
    if std::fs::File::open(&locked).is_err() {
        names.push(flat('1'));
    }
    for name in &names {
        std::fs::write(a.join(name), ours(b"preview")).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let from = a.clone();
    std::thread::spawn(move || tx.send(migrate(&from, &b, Existing::Discard)));
    let (done, failed) = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("migrate never waits on a FIFO");
    assert_eq!((done, failed.len()), (0, names.len()), "{failed:?}");
    for name in &names {
        assert_eq!(std::fs::read(a.join(name)).unwrap(), ours(b"preview"), "{name} kept under its name");
    }
    assert!(scan(&a).1.is_empty(), "nothing left aside");
    let _ = std::fs::remove_dir_all(&base);
}

/// Only a file named like a preview of its shard, plus the aside suffix, is taken for a preview set
/// aside. One whose name was taken again by a damaged preview stays aside with Leave and is never
/// overwritten by it; Move and Delete take it with the folder's other previews.
#[test]
fn only_our_set_aside_previews_are_recovered_and_none_is_overwritten() {
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for existing in [Existing::Leave, Existing::Move, Existing::Discard] {
        let base = temp(&format!("aside-names-{existing:?}"));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(a.join("a1")).unwrap();
        std::fs::create_dir_all(a.join("b2")).unwrap();
        std::fs::create_dir_all(b.join("a1")).unwrap();
        let strangers = [a.join("a1").join("notes.lcsp.aside"), a.join("b2").join("a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp.aside")];
        for path in &strangers {
            std::fs::write(path, b"not ours").unwrap();
        }
        let earlier = a.join("a1").join(format!("{name}{ASIDE}"));
        std::fs::write(&earlier, ours(b"earlier")).unwrap();
        std::fs::write(a.join("a1").join(name), ours(b"later")).unwrap();
        std::fs::write(b.join("a1").join(name), ours(b"separate copy")).unwrap();
        let (done, failed) = migrate(&a, &b, existing);
        if existing == Existing::Leave {
            // both damaged: neither replaces the other, and the collision is reported
            assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
            assert_eq!(std::fs::read(&earlier).unwrap(), ours(b"earlier"), "the earlier preview set aside is not overwritten");
            assert_eq!(std::fs::read(a.join("a1").join(name)).unwrap(), ours(b"later"));
            assert_eq!(scan(&a).1, vec![earlier]);
        } else {
            // the one set aside goes first, so it is not in the way of the other's proof
            assert_eq!((done, failed.len()), (2, 0), "{existing:?}: {failed:?}");
            assert_eq!(scan(&a), (Vec::new(), Vec::new()), "{existing:?}: nothing of ours is left in the old folder");
        }
        for path in &strangers {
            assert_eq!(std::fs::read(path).unwrap(), b"not ours", "{existing:?}: {} left alone", path.display());
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A preview set aside that can't be put back under its name is reported, not dropped in silence.
#[cfg(unix)]
#[test]
fn a_failed_recovery_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp("aside-locked");
    let (a, b) = (base.join("a"), base.join("b"));
    let shard = a.join("a1");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let aside = shard.join(format!("a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp{ASIDE}"));
    std::fs::write(&aside, [MAGIC, b"kept"].concat()).unwrap();
    std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o555)).unwrap();
    // a privileged user renames inside a read-only folder anyway: nothing to check then
    if std::fs::write(shard.join("probe"), b"").is_err() {
        let (done, failed) = migrate(&a, &b, Existing::Leave);
        assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
        assert_eq!(std::fs::read(&aside).unwrap(), [MAGIC, b"kept"].concat());
    }
    std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn damaged_proxies_are_invalid_and_never_kept_over_good_ones() {
    let base = temp("valid");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let good = encode(&img, None).unwrap();
    let name = flat('1');
    let (src, dst) = (a.join(&name), b.join("11").join(&name));
    std::fs::write(&src, &good).unwrap();
    assert!(is_valid(&src));
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    for cut in [good.len() - 1, good.len() / 2, 10, 0] {
        std::fs::write(&dst, &good[..cut]).unwrap();
        assert!(!is_valid(&dst), "cut at {cut}");
    }
    assert!(!is_valid(&b.join("missing.lcsp")));
    // moving onto a damaged copy of ours replaces it instead of deleting the good one
    std::fs::write(&dst, &good[..good.len() / 2]).unwrap();
    assert_eq!(migrate(&a, &b, Existing::Move), (1, Vec::new()));
    assert_eq!(std::fs::read(&dst).unwrap(), good);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn camera_tone_travels_with_the_proxy() {
    let tone = CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.17f32.powi(i as i32);
        [x, 0.95 * (1.0 - (-2.7 * x).exp())]
    }))
    .unwrap();
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let info = lightcraft_pipeline::SourceInfo { raw: true, camera_tone: Some(tone), ..Default::default() };
    let bytes = encode(&img, Some(&info)).unwrap();
    assert_eq!(decode(&bytes).unwrap().1, Some(tone));
    let dir = temp("tone");
    let path = dir.join("t.lcsp");
    std::fs::write(&path, &bytes).unwrap();
    // the longer header is still read by the validity check, and the curve by `load`
    assert!(is_valid(&path));
    let loaded = load(&path).unwrap();
    assert_eq!(loaded.camera_tone, Some(tone));
    let header = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    assert_eq!(loaded.info_or(header).camera_tone, Some(tone));
    // a hostile curve (reversing knots) is ignored, not trusted
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let mut head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    let mut knots: Vec<[f32; 2]> = serde_json::from_value(head["tone"]["knots"].clone()).unwrap();
    knots.swap(3, 4);
    head["tone"]["knots"] = serde_json::json!(knots);
    let mut hostile = MAGIC.to_vec();
    hostile.extend_from_slice(head.to_string().as_bytes());
    hostile.extend_from_slice(&bytes[nl..]);
    let (pixels, tone, _) = decode(&hostile).unwrap();
    assert_eq!((pixels.width, tone), (img.width, None));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn facts_and_mattes_travel_with_the_proxy() {
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let mut mattes = Mattes::default();
    mattes.push(MatteKind::Sky, Image { width: 16, height: 10, data: vec![255; 160] });
    let info = SourceInfo {
        raw: true,
        as_shot_temp: 4200.0,
        as_shot_tint: -5.0,
        legacy_relative_wb: true,
        mattes: Some(std::sync::Arc::new(mattes)),
        ..Default::default()
    };
    let bytes = encode(&img, Some(&info)).unwrap();
    let (_, _, back) = decode(&bytes).unwrap();
    let back = back.expect("the facts are read back");
    assert_eq!((back.as_shot_temp, back.as_shot_tint, back.legacy_relative_wb), (4200.0, -5.0, true));
    assert_eq!(back.mattes.expect("the mattes are read back").bytes(), 160);
    // a proxy cut inside its tail is incomplete (rebuilt, not taken for a source of facts)
    let dir = temp("facts");
    let path = dir.join("f.lcsp");
    std::fs::write(&path, &bytes[..bytes.len() - 8]).unwrap();
    assert!(!is_valid(&path));
    let _ = std::fs::remove_dir_all(&dir);
    // an old proxy (no tail) has no facts, and neither has one with a malformed tail
    assert!(decode(&encode(&img, None).unwrap()).unwrap().2.is_none());
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let mut head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    head["tail"] = serde_json::json!(bytes.len());
    let mut lying = MAGIC.to_vec();
    lying.extend_from_slice(head.to_string().as_bytes());
    lying.extend_from_slice(&bytes[nl..]);
    assert!(decode(&lying).map(|(_, _, i)| i.is_none()).unwrap_or(true), "an over-large tail is not trusted");
}

#[test]
fn attenuation_round_trips_without_breaking_older_smart_preview_readers() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp, LensSource, VignettePolynomial};
    let vignette = EmbeddedVignette { k: VignettePolynomial::Attenuation { attenuation: [-0.8, -0.3, 0.05] }, radius: 0.6, ..Default::default() };
    let lens = EmbeddedLens { source: LensSource::Database, warp: Some(EmbeddedWarp::default()), vignette: Some(vignette), ..Default::default() };
    let info = SourceInfo { raw: true, as_shot_temp: 4200.0, lens: Some(lens), ..Default::default() };
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let bytes = encode(&img, Some(&info)).unwrap();
    let back = decode(&bytes).unwrap().2.unwrap();
    assert_eq!(back.lens, info.lens);
    // Older readers parse the entire tail in one go, including the five-element gain if present.
    #[derive(serde::Deserialize)]
    struct LegacyGain {
        k: [f64; 5],
    }
    #[derive(serde::Deserialize)]
    struct LegacyLens {
        warp: Option<EmbeddedWarp>,
        vignette: Option<LegacyGain>,
    }
    #[derive(serde::Deserialize)]
    struct LegacyFacts {
        raw: bool,
        as_shot_temp: f64,
        lens: LegacyLens,
    }
    let head: serde_json::Value = serde_json::from_slice(bytes[MAGIC.len()..].split(|&b| b == b'\n').next().unwrap()).unwrap();
    let tail = &bytes[bytes.len() - head["tail"].as_u64().unwrap() as usize..];
    let size = u32::from_le_bytes(tail[..4].try_into().unwrap()) as usize;
    let old: LegacyFacts = serde_json::from_slice(&tail[4..4 + size]).unwrap();
    assert!(old.raw);
    assert_eq!(old.as_shot_temp, info.as_shot_temp);
    assert_eq!(old.lens.warp, lens.warp);
    assert!(old.lens.vignette.map(|v| v.k).is_none());
    let mut facts: serde_json::Value = serde_json::from_slice(&tail[4..4 + size]).unwrap();
    facts["lens_attenuation"] = serde_json::json!({"unknown": true});
    let intact: SmartFacts = serde_json::from_value(facts).unwrap();
    assert!(intact.raw && intact.lens_attenuation.is_none());
    assert_eq!(intact.lens.unwrap().warp, lens.warp);
}

#[test]
fn proxy_keeps_source_facts_at_its_matte_limit_and_refuses_more() {
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let info = |count| {
        let mut mattes = Mattes::default();
        for _ in 0..count {
            mattes.push(MatteKind::Person, Image { width: 1, height: 1, data: vec![255] });
        }
        SourceInfo { raw: true, as_shot_temp: 4200.0, mattes: Some(std::sync::Arc::new(mattes)), ..Default::default() }
    };
    let bytes = encode(&img, Some(&info(MAX_STORED_MATTES))).unwrap();
    let (_, _, stored) = decode(&bytes).unwrap();
    let stored = stored.expect("a proxy at the limit retains its source facts");
    assert_eq!(stored.as_shot_temp, 4200.0);
    assert_eq!(stored.mattes.unwrap().iter().count(), MAX_STORED_MATTES);
    let error = encode(&img, Some(&info(MAX_STORED_MATTES + 1))).unwrap_err();
    assert!(error.contains("semantic mattes"), "{error}");
}

#[test]
fn roundtrip_keeps_the_picture() {
    let img = lightcraft_scenes::demo_library()[0].render(160, 100);
    let (back, tone, _) = decode(&encode(&img, None).unwrap()).unwrap();
    assert_eq!((back.width, back.height), (img.width, img.height));
    assert!(tone.is_none());
    let mut err = 0.0f64;
    for (a, b) in img.data.iter().zip(&back.data) {
        for k in 0..3 {
            let (x, y) = (linear_to_srgb(a[k].clamp(0.0, 1.0)), linear_to_srgb(b[k].clamp(0.0, 1.0)));
            err += ((x - y) as f64).abs();
        }
    }
    let mean = err / (img.data.len() * 3) as f64;
    assert!(mean < 0.02, "mean encoded error {mean}");
    assert!(decode(b"nope").is_err());
}

/// A smooth, deterministic stand-in for a photo: a bright, near-neutral "sky" crossing over into
/// a saturated colour field, every value inside 0..1 so the proxy's 0.05 % highlight clip never
/// enters what is measured. Built from a rendered demo scene so the dimensions and the flat
/// row-major layout are the real ones.
fn smooth_scene(w: usize, h: usize) -> Rgb32f {
    let mut img = lightcraft_scenes::demo_library()[0].render(w, h);
    let (w, h) = (img.width.max(1), img.height.max(1));
    for (i, px) in img.data.iter_mut().enumerate() {
        let u = (i % w) as f32 / (w - 1).max(1) as f32;
        let v = (i / w) as f32 / (h - 1).max(1) as f32;
        let t = (v * v * (3.0 - 2.0 * v)).clamp(0.0, 1.0); // smoothstep: a fade, not a step
        let sky = [0.10 + 0.70 * v, 0.14 + 0.72 * v, 0.30 + 0.62 * v];
        let field = [0.86 - 0.26 * u, 0.18 + 0.62 * u, 0.12 + 0.30 * (1.0 - u)];
        *px = std::array::from_fn(|k| (sky[k] * (1.0 - t) + field[k] * t).clamp(0.0, 1.0));
    }
    img
}

/// CIE L*a*b* (D65) of a scene-linear colour: the perceptual yardstick a proxy is held to. The
/// input is clamped into 0..1, the only range a proxy ever stores.
fn lab(c: [f32; 3]) -> [f64; 3] {
    let (r, g, b) = (c[0].clamp(0.0, 1.0) as f64, c[1].clamp(0.0, 1.0) as f64, c[2].clamp(0.0, 1.0) as f64);
    let (x, y, z) =
        ((0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047, 0.2126 * r + 0.7152 * g + 0.0722 * b, (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883);
    let f = |t: f64| if t > 216.0 / 24389.0 { t.cbrt() } else { (841.0 / 108.0) * t + 4.0 / 29.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// The mean CIE76 ΔE between two same-sized scene-linear images: monotone in CIEDE2000 for a
/// low-contrast, near-neutral difference like a proxy's, and enough to rank two encoders.
fn mean_delta_e(a: &Rgb32f, b: &Rgb32f) -> f64 {
    let n = a.data.len().min(b.data.len());
    if n == 0 {
        return 0.0;
    }
    (0..n)
        .map(|i| {
            let (p, q) = (lab(a.data[i]), lab(b.data[i]));
            ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
        })
        .sum::<f64>()
        / n as f64
}

/// A deliberately frozen copy of the pixel mapping and container this module used before the
/// quality raise: the 99.95 % highlight scale, the sRGB 8-bit mapping, JPEG quality 92, and the
/// version-1 header (width, height, scale and camera-look fit — no encode version). A copy on
/// purpose: it must not follow `encode` as that changes, so the fidelity test measures what the
/// quality raise bought instead of trusting a written-down number.
fn encode_at_q92(img: &Rgb32f) -> Vec<u8> {
    let mut lum: Vec<f32> = img.data.iter().map(|c| c[0].max(c[1]).max(c[2])).filter(|v| v.is_finite()).collect();
    let scale = if lum.is_empty() {
        1.0
    } else {
        let k = ((lum.len() as f64) * 0.9995) as usize;
        let k = k.min(lum.len() - 1);
        let (_, v, _) = lum.select_nth_unstable_by(k, f32::total_cmp);
        v.max(1.0)
    };
    let data: Vec<[u8; 4]> = img
        .data
        .iter()
        .map(|c| {
            let e = |v: f32| (linear_to_srgb((v / scale).clamp(0.0, 1.0)) * 255.0).round() as u8;
            [e(c[0]), e(c[1]), e(c[2]), 255]
        })
        .collect();
    let rgba = Rgba8 { width: img.width, height: img.height, data };
    let jpg = lightcraft_codecs::encode_jpeg(
        &lightcraft_codecs::EncodeImage::rgba8(&rgba),
        92,
        lightcraft_codecs::ChromaSubsampling::S444,
        &Default::default(),
    )
    .unwrap();
    // the version-1 container the decoder needs: magic, header, JPEG — and no `enc` field
    let mut out = MAGIC.to_vec();
    let head = serde_json::json!({"w": img.width, "h": img.height, "scale": scale, LOOK_FIELD: crate::camera_preview::LOOK_VERSION});
    out.extend_from_slice(head.to_string().as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&jpg);
    out
}

/// The mean CIE76 ΔE between two same-sized scene-linear images, each reduced first to one
/// sample per 8×8 block — the block's mean colour. JPEG stores a block's DC coefficient, its
/// mean, and rebuilds the whole block from it, so a proxy differs from the original by a
/// constant per block: the "8×8 block pattern" a preview shows. Averaging a block's 64 pixels
/// keeps that constant while shrinking the 8-bit sRGB rounding the two encoders share
/// eightfold, which is what a per-pixel ΔE drowns in.
fn mean_block_delta_e(a: &Rgb32f, b: &Rgb32f) -> f64 {
    let w = a.width.min(b.width).max(1);
    let h = a.height.min(b.height).max(1);
    let (mut sum, mut n) = (0.0f64, 0usize);
    for by in (0..h).step_by(8) {
        for bx in (0..w).step_by(8) {
            let (mut sa, mut sb, mut count) = ([0.0f64; 3], [0.0f64; 3], 0u32);
            for y in by..(by + 8).min(h) {
                for x in bx..(bx + 8).min(w) {
                    if let (Some(ca), Some(cb)) = (a.data.get(y * a.width + x), b.data.get(y * b.width + x)) {
                        for k in 0..3 {
                            sa[k] += f64::from(ca[k]);
                            sb[k] += f64::from(cb[k]);
                        }
                        count += 1;
                    }
                }
            }
            let d = f64::from(count.max(1));
            let (pa, pb) = (
                lab([(sa[0] / d) as f32, (sa[1] / d) as f32, (sa[2] / d) as f32]),
                lab([(sb[0] / d) as f32, (sb[1] / d) as f32, (sb[2] / d) as f32]),
            );
            sum += ((pa[0] - pb[0]).powi(2) + (pa[1] - pb[1]).powi(2) + (pa[2] - pb[2]).powi(2)).sqrt();
            n += 1;
        }
    }
    sum / n.max(1) as f64
}

/// for [`a_smooth_proxy_keeps_the_scene_closer_than_the_old_quality`] to pass. The shared 8-bit
/// sRGB quantization floor both encoders share caps the achievable ratio at 0.632 on this scene,
/// a no-op encoder scores 1.000, and this is their geometric midpoint: it fails the moment the
/// quality raise is reverted and never trips on the honest result (measured 0.683).
const PROXY_BLOCK_GAIN: f64 = 0.8;

#[test]
fn a_smooth_proxy_keeps_the_scene_closer_than_the_old_quality() {
    let img = smooth_scene(256, 160);
    let ours = decode(&encode(&img, None).unwrap()).unwrap().0;
    let before = decode(&encode_at_q92(&img)).unwrap().0;
    let block = (mean_block_delta_e(&img, &ours), mean_block_delta_e(&img, &before));
    let pixel = (mean_delta_e(&img, &ours), mean_delta_e(&img, &before));
    println!(
        "smooth-scene proxy round-trip: block-mean ΔE76 {:.3} at q{JPEG_QUALITY} vs {:.3} at q92 \
             (per-pixel {:.3} vs {:.3})",
        block.0, block.1, pixel.0, pixel.1
    );
    assert!(block.1 > 0.0, "the old encoder must measure something to compare against");
    assert!(
        block.0 <= PROXY_BLOCK_GAIN * block.1,
        "q{JPEG_QUALITY} leaves a block-mean ΔE of {:.3}, not the ≤{:.3} the quality raise should buy over q92's {:.3} \
             (the 8-bit sRGB floor caps the achievable ratio at ~0.63 on this scene)",
        block.0,
        PROXY_BLOCK_GAIN * block.1,
        block.1
    );
}

/// Check that a proxy created by an older encoder version is stale.
#[test]
fn a_proxy_from_the_previous_look_version_is_stale() {
    let dir = temp("look-version");
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let bytes = encode(&img, None).unwrap();
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    let path = dir.join("p.lcsp");
    std::fs::write(&path, &bytes).unwrap();
    assert!(!is_stale(&path), "this build's own proxy is up to date");
    // Look 27 already recorded the lens identity, but did not align CR3 fits with lens geometry.
    // Like the earlier proxies, it remains readable offline and is rebuilt from the online original.
    for version in [13, 14, 27] {
        let mut older = head.clone();
        older[LOOK_FIELD] = serde_json::json!(version);
        let mut old = MAGIC.to_vec();
        old.extend_from_slice(older.to_string().as_bytes());
        old.extend_from_slice(&bytes[nl..]);
        std::fs::write(&path, &old).unwrap();
        assert!(is_valid(&path), "look {version} remains readable");
        assert!(is_stale(&path), "look {version} is rebuilt");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_proxy_from_an_older_encode_is_stale() {
    let dir = temp("encode-version");
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let bytes = encode(&img, None).unwrap();
    let path = dir.join("p.lcsp");
    std::fs::write(&path, &bytes).unwrap();
    assert!(!is_stale(&path), "this build's own proxy is up to date");
    // one written before the encode version was recorded is not
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    assert_eq!(head[ENC_FIELD].as_u64(), Some(ENCODE_VERSION));
    assert_eq!(head[SOURCE_FIELD].as_u64(), Some(u64::from(SOURCE_VERSION)));
    let mut older = head.as_object().cloned().unwrap_or_default();
    older.remove(ENC_FIELD);
    let mut old = MAGIC.to_vec();
    old.extend_from_slice(serde_json::Value::Object(older).to_string().as_bytes());
    old.extend_from_slice(&bytes[nl..]);
    std::fs::write(&path, &old).unwrap();
    assert!(is_valid(&path), "losing the field keeps the file readable");
    assert!(is_stale(&path), "an older encoding is rebuilt");
    // the marker records both versions, and one from before the encode version forces a scan
    assert!(!look_checked(&dir));
    mark_look_checked(&dir).unwrap();
    assert!(look_checked(&dir));
    std::fs::write(dir.join(LOOK_MARKER), "99\n").unwrap();
    assert!(!look_checked(&dir), "a look-only marker is not enough to skip the rebuild");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shard link in the new folder can't send a preview out of the roots, and one in the old folder is left alone.
#[cfg(unix)]
#[test]
fn a_shard_link_does_not_take_a_migration_out_of_the_roots() {
    use crate::file_access::{AutomationRoots, confine};
    let base = std::env::temp_dir().join(format!("lc-smart-shard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (root, outside) = (base.join("root"), base.join("outside"));
    let (old, new) = (root.join("old"), root.join("new"));
    let name = format!("ab{}.lcsp", "0".repeat(30));
    std::fs::create_dir_all(old.join("ab")).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let img = lightcraft_scenes::demo_library()[0].render(64, 40);
    let preview = encode(&img, None).unwrap();
    std::fs::write(old.join("ab").join(&name), &preview).unwrap();
    std::os::unix::fs::symlink(&outside, new.join("ab")).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let (moved, failed) = confine(Some(&roots), || migrate(&old, &new, Existing::Move));
    assert_eq!(moved, 0);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("outside the write root"), "{failed:?}");
    assert!(old.join("ab").join(&name).is_file(), "the preview stays");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing goes outside");

    // a link in the old folder isn't a preview: not removed, and what it points to isn't either
    let secret = outside.join("secret.lcsp");
    std::fs::write(&secret, b"secret").unwrap();
    let linked = format!("cd{}.lcsp", "0".repeat(30));
    std::fs::create_dir_all(old.join("cd")).unwrap();
    std::os::unix::fs::symlink(&secret, old.join("cd").join(&linked)).unwrap();
    let (discarded, failed) = confine(Some(&roots), || migrate(&old, &new, Existing::Discard));
    assert_eq!((discarded, failed.len()), (1, 0), "{failed:?}");
    assert!(old.join("cd").join(&linked).symlink_metadata().is_ok());
    assert_eq!(std::fs::read(&secret).unwrap(), b"secret");
    let _ = std::fs::remove_dir_all(&base);
}

/// The library folder is the operator's, so a smart preview is written there even when that folder
/// is outside both roots. The source is a photo the catalog names: outside the roots it is not read.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_library_outside_the_roots_builds_its_smart_previews() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp("library-previews");
    let (root, lib, outside) = (base.join("root"), base.join("lib"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let png = |tint: u8| {
        let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 8) as u8, tint, (y * 8) as u8, 255]);
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()
    };
    let photo = root.join("a.png");
    let secret = outside.join("secret.png");
    std::fs::write(&photo, png(40)).unwrap();
    std::fs::write(&secret, png(200)).unwrap();

    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();
    confine(Some(&roots), || s.execute("library.import", &serde_json::json!({"paths": [photo.to_string_lossy()]}))).unwrap();
    let id = s
        .catalog
        .photos()
        .find(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path.ends_with("a.png")))
        .map(|p| p.id.0)
        .unwrap();
    let built = confine(Some(&roots), || s.execute("library.smartPreviews", &serde_json::json!({"ids": [id]}))).unwrap();
    assert_eq!(built["built"], 1, "{built}");
    assert_eq!(built["failed"].as_array().map(|a| a.len()), Some(0), "{built}");
    assert_eq!(stats(&dir(&lib)).0, 1, "the preview lands in the library, outside both roots");

    let refused =
        confine(Some(&roots), || s.execute("library.import", &serde_json::json!({"paths": [secret.to_string_lossy()]}))).unwrap_err().to_string();
    assert!(refused.contains("automation"), "{refused}");
    s.execute("library.import", &serde_json::json!({"paths": [secret.to_string_lossy()]})).unwrap();
    let outside_id = s
        .catalog
        .photos()
        .find(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path.ends_with("secret.png")))
        .map(|p| p.id.0)
        .unwrap();
    let again = confine(Some(&roots), || s.execute("library.smartPreviews", &serde_json::json!({"ids": [outside_id]}))).unwrap();
    assert_eq!(again["built"], 0, "{again}");
    let failed = again["failed"].to_string();
    assert!(failed.contains("automation"), "{again}");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn proraw_tone_travels_with_the_proxy() {
    use lightcraft_develop::{DevelopSettings, Process};
    use lightcraft_pipeline::proraw::{PRORAW_TONE_KNOTS, ProRawTone};
    use lightcraft_pipeline::tone::CameraTone;
    use lightcraft_pipeline::{RenderRequest, render};

    let knots = (0..PRORAW_TONE_KNOTS).map(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / (PRORAW_TONE_KNOTS - 1) as f32);
        [x, (x / (x + 0.1)).min(0.999)]
    });
    let tone = ProRawTone::new(knots.collect(), -0.3, Some(-4.0)).unwrap();
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let camera_tone = CameraTone::new(std::array::from_fn(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
        [x, 0.98 * x.sqrt()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, camera_tone: Some(camera_tone), proraw: Some(std::sync::Arc::new(tone.clone())), ..Default::default() };
    let bytes = encode(&img, Some(&info)).unwrap();
    let back = decode(&bytes).unwrap().2.expect("the facts are read back");
    assert_eq!(back.proraw.as_deref(), Some(&tone));
    let v17 = DevelopSettings { process: Process::V17.version(), ..Default::default() };
    assert!(lightcraft_pipeline::proraw::active(&v17, &back).is_some());

    // A v3 proxy predates the curve field. V17 keeps the V16 rendering when the field is missing.
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    let tail = head["tail"].as_u64().unwrap() as usize;
    let t = &bytes[bytes.len() - tail..];
    let n = u32::from_le_bytes(t[..4].try_into().unwrap()) as usize;
    let mut facts: serde_json::Value = serde_json::from_slice(&t[4..4 + n]).unwrap();
    assert!(facts.as_object_mut().unwrap().remove("proraw").is_some());
    let rewrite = |head: &serde_json::Value, facts: &serde_json::Value| {
        let facts = facts.to_string().into_bytes();
        let mut new_tail = (facts.len() as u32).to_le_bytes().to_vec();
        new_tail.extend_from_slice(&facts);
        new_tail.extend_from_slice(&t[4 + n..]);
        let mut head = head.clone();
        head["tail"] = serde_json::json!(new_tail.len());
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(head.to_string().as_bytes());
        out.extend_from_slice(&bytes[nl..bytes.len() - tail]);
        out.extend_from_slice(&new_tail);
        out
    };
    let mut v3_head = head.clone();
    v3_head[ENC_FIELD] = serde_json::json!(3);
    let old = rewrite(&v3_head, &facts);
    let (pixels, _, back) = decode(&old).unwrap();
    let back = back.expect("the older facts are still read");
    assert!(back.raw && back.proraw.is_none());
    assert_eq!(back.camera_tone, Some(camera_tone));
    assert!(lightcraft_pipeline::proraw::active(&v17, &back).is_none());
    let v16 = DevelopSettings { process: Process::V16.version(), ..v17.clone() };
    let req = RenderRequest::fit(pixels.width, pixels.height);
    assert_eq!(render(&pixels, &back, &v17, &req).image.data, render(&pixels, &back, &v16, &req).image.data);

    // An invalid curve field is ignored instead of dropping the rest of the stored facts.
    facts["proraw"] = serde_json::json!({"knots": [], "baseline_ev": 0.0, "key": null});
    let damaged = rewrite(&head, &facts);
    let back = decode(&damaged).unwrap().2.expect("valid facts survive an invalid proraw field");
    assert!(back.raw && back.proraw.is_none());
    assert_eq!(back.camera_tone, Some(camera_tone));
}

/// Versions 5 and 6 only add the colour facts of a camera with measured looks, so a version 4 proxy of any other photo
/// is still current, and an older one is stale for every photo.
#[test]
fn the_latest_encode_bump_only_stales_photos_of_cameras_with_measured_looks() {
    let fit = u64::from(crate::camera_preview::LOOK_VERSION);
    let head = |enc: u64| serde_json::json!({LOOK_FIELD: fit, ENC_FIELD: enc, LENS_FIELD: 123});
    for look in [true, false] {
        assert!(!header_is_stale(&head(ENCODE_VERSION_MEASURED), look, true, 123), "a current proxy");
        assert!(!header_is_stale(&head(ENCODE_VERSION_MEASURED), look, false, 123), "a current proxy");
        assert!(header_is_stale(&head(ENCODE_VERSION_MEASURED - 1), look, true, 123), "a camera with measured looks needs version 6");
        assert!(!header_is_stale(&head(ENCODE_VERSION_PLAIN), look, false, 123), "another camera keeps its version 4 proxy");
        assert!(header_is_stale(&head(ENCODE_VERSION_PLAIN - 1), look, false, 123), "an older encoding is stale for every photo");
    }
    // a kept version 4 proxy of a fitted photo is still checked against the lens database
    assert!(header_is_stale(&head(ENCODE_VERSION_PLAIN), true, false, 456));
    assert!(!header_is_stale(&head(ENCODE_VERSION_PLAIN), false, false, 456));
}

/// A lens database changes the geometry used to align the fitted camera look, although the fit
/// algorithm version stays the same. Keep these checks independent of process-global environment.
#[test]
fn lens_database_changes_rebuild_fitted_smart_previews_and_scan_markers() {
    let fit = u64::from(crate::camera_preview::LOOK_VERSION);
    let mut head = serde_json::json!({LOOK_FIELD: fit, ENC_FIELD: ENCODE_VERSION, LENS_FIELD: 123});
    assert!(!header_is_stale(&head, true, true, 123));
    for next_db in [0, 456] {
        assert!(header_is_stale(&head, true, true, next_db), "removing or replacing the database rebuilds fitted pixels");
        assert!(!header_is_stale(&head, false, true, next_db), "non-fitted photos do not depend on lens alignment");
        assert!(!marker_is_current(&[fit, ENCODE_VERSION, 123], next_db), "the folder must be scanned again");
    }
    assert!(marker_is_current(&[fit, ENCODE_VERSION, 123], 123));
    head.as_object_mut().unwrap().remove(LENS_FIELD);
    assert!(header_is_stale(&head, true, true, 123), "adding a database rebuilds legacy fits");
    assert!(header_is_stale(&head, true, true, 0), "a legacy fit may have used a database that is no longer installed");
    head[LENS_FIELD] = serde_json::json!(0);
    assert!(!header_is_stale(&head, true, true, 0), "an explicit no-database identity remains valid");
    assert!(!marker_is_current(&[fit, ENCODE_VERSION], 123), "old markers require a new scan");
    for field in [LOOK_FIELD, ENC_FIELD] {
        let mut newer = head.clone();
        newer[field] = serde_json::json!(newer[field].as_u64().unwrap() + 1);
        assert!(!header_is_stale(&newer, true, true, 123), "a different database does not downgrade newer proxies");
    }
    assert!(!marker_is_current(&[fit + 1, ENCODE_VERSION, 456], 123));
    assert!(marker_is_current(&[fit + 1, ENCODE_VERSION, 456], 456));
    assert!(!marker_is_current(&[fit, ENCODE_VERSION + 1, 456], 123));
}

#[test]
fn smart_preview_from_another_database_stays_decodable_offline() {
    let image = lightcraft_scenes::demo_library()[0].render(64, 40);
    let bytes = encode(&image, None).unwrap();
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let mut head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    head[LENS_FIELD] = serde_json::json!(crate::lens_profiles::cache_key().wrapping_add(1));
    let mut changed = MAGIC.to_vec();
    changed.extend_from_slice(head.to_string().as_bytes());
    changed.extend_from_slice(&bytes[nl..]);
    let dir = temp("lens-database-offline");
    let path = dir.join("old.lcsp");
    std::fs::write(&path, &changed).unwrap();
    assert!(is_stale_for(&path, true, true), "the public disk check compares the current lens identity");
    assert!(!is_stale_for(&path, false, true), "non-fitted photos do not depend on the lens database");
    assert!(is_valid(&path), "staleness does not invalidate the offline copy");
    let decoded = load(&path).unwrap();
    assert!(decoded.from_proxy);
    assert_eq!((decoded.image.width, decoded.image.height), (image.width, image.height));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_lens_identity_is_kept_by_encoder_and_scan_marker() {
    let dir = temp("captured-lens");
    let image = Rgb32f::new(16, 16);
    let captured = crate::lens_profiles::cache_key().wrapping_add(1);
    let bytes = encode_with_lens_key(&image, None, captured).unwrap();
    let start = MAGIC.len();
    let end = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
    let head: serde_json::Value = serde_json::from_slice(&bytes[start..end]).unwrap();
    assert_eq!(head[LENS_FIELD], serde_json::json!(captured), "encoding must not read a later identity");
    mark_look_checked_with_lens_key(&dir, captured).unwrap();
    assert!(marker_is_current(&marker(&dir, LOOK_MARKER), captured));
    assert!(!look_checked(&dir), "a captured older identity does not mark the current database checked");

    let future_fit = u64::from(crate::camera_preview::LOOK_VERSION) + 1;
    std::fs::write(dir.join(LOOK_MARKER), format!("{future_fit} {ENCODE_VERSION} 42 99\n")).unwrap();
    mark_look_checked_with_lens_key(&dir, captured).unwrap();
    assert_eq!(marker(&dir, LOOK_MARKER), [future_fit, ENCODE_VERSION, 42, 99]);
    assert!(!look_checked(&dir), "a newer version cannot cover the current lens identity");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The original bytes stay the same when a decoder's interpretation changes.
#[test]
fn raw_proxy_names_distinguish_sensor_and_preview_pixels() {
    use lightcraft_catalog::{PhotoId, Source};
    for format in ["DNG", "NEF", "ORF"] {
        let mut sensor = Photo::new(PhotoId(1), Source::File { path: "photo.raw".into() }, "photo.raw", format, 8, 8, "");
        sensor.kind = lightcraft_catalog::MediaKind::Raw;
        let mut preview = sensor.clone();
        preview.preview_only = Some("old decoder".into());
        assert_eq!(crate::media::content_key(&sensor), crate::media::content_key(&preview));
        assert_ne!(file_name(&sensor), file_name(&preview), "{format}: the two interpretations must never overwrite each other");
    }
}

#[test]
fn legacy_raw_proxies_require_matching_recorded_interpretation() {
    use lightcraft_catalog::{PhotoId, Source};
    for expected in [false, true] {
        for recorded in [None, Some(false), Some(true)] {
            let dir = crate::tests::TestDir::new(&format!("raw-legacy-{expected}-{recorded:?}"));
            let mut photo =
                Photo::new(PhotoId(1), Source::File { path: dir.join("offline.dng").to_string_lossy().into() }, "offline.dng", "DNG", 8, 8, "");
            photo.kind = lightcraft_catalog::MediaKind::Raw;
            photo.preview_only = (!expected).then(|| "old decoder".into());
            let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&photo)).finish();
            let old = dir.join(format!("{:032x}.lcsp", hash.0));
            let info = recorded.map(|raw| SourceInfo { raw, ..Default::default() });
            let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), info.as_ref()).unwrap();
            std::fs::write(&old, &bytes).unwrap();
            assert!(file_path(&dir, &photo).exists(), "retention still sees the legacy file");
            let mut media = crate::media::MediaCache::default();
            media.smart_dir = Some(dir.to_path_buf());
            let source = media.source_ref(&photo, crate::media::SourceLevel::Preview).load_source();
            assert_eq!(source.is_ok(), recorded == Some(expected), "expected={expected}, recorded={recorded:?}");
            assert_eq!(std::fs::read(&old).unwrap(), bytes, "incompatible legacy data stays on disk");
        }
    }
}

#[test]
fn ordinary_jpeg_legacy_proxy_without_facts_remains_usable() {
    use lightcraft_catalog::{PhotoId, Source};
    let dir = crate::tests::TestDir::new("jpeg-legacy-no-facts");
    let photo = Photo::new(PhotoId(1), Source::File { path: dir.join("offline.jpg").to_string_lossy().into() }, "offline.jpg", "JPEG", 8, 8, "");
    let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&photo)).finish();
    let old = dir.join(format!("{:032x}.lcsp", hash.0));
    let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), None).unwrap();
    std::fs::write(&old, &bytes).unwrap();
    assert_eq!(file_name(&photo), old.file_name().unwrap().to_string_lossy());
    assert_eq!(file_path(&dir, &photo), old);
    let mut media = crate::media::MediaCache::default();
    media.smart_dir = Some(dir.to_path_buf());
    let source = media.source_ref(&photo, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(source.from_proxy);
    assert!(source.info.is_none());
}

#[test]
fn folder_marker_replaces_lens_fingerprints_in_either_direction_and_preserves_newer_provenance() {
    let dir = temp("lens-marker-upgrade");
    let fit = u64::from(crate::camera_preview::LOOK_VERSION);
    let enc = ENCODE_VERSION;
    for (look, encoding, old_key, expected_key) in [(fit, enc, 2, 5), (fit, enc, 99, 5), (fit, enc + 1, 99, 99)] {
        std::fs::write(dir.join(LOOK_MARKER), format!("{look} {encoding} {old_key} 71")).unwrap();
        mark_look_checked_with_lens_key(&dir, 5).unwrap();
        assert_eq!(marker(&dir, LOOK_MARKER), [look, encoding, expected_key, 71]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_scan_cannot_clear_pending_behind_a_newer_marker_for_another_database() {
    let dir = temp("lens-marker-pending");
    let fit = u64::from(crate::camera_preview::LOOK_VERSION);
    let key = crate::lens_profiles::cache_key();
    let other_key = key.wrapping_add(1);
    std::fs::write(dir.join(LOOK_MARKER), format!("{} {ENCODE_VERSION} {key} 71", fit + 1)).unwrap();
    assert!(look_checked(&dir));

    invalidate_look_check_for_write(&dir, other_key).unwrap();
    mark_look_checked_with_lens_key(&dir, other_key).unwrap();
    assert_eq!(marker(&dir, LOOK_MARKER), [fit + 1, ENCODE_VERSION, key, 71]);
    assert!(!look_checked(&dir), "newer provenance for this key cannot cover a later write under a different key");

    mark_look_checked_with_lens_key(&dir, key).unwrap();
    assert!(look_checked(&dir), "a stable scan with the recorded key clears pending");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A tail holding more mattes than any real preview is not trusted; a normal count is.
#[test]
fn a_tail_with_too_many_mattes_is_not_trusted() {
    let img = lightcraft_scenes::demo_library()[0].render(32, 20);
    let mut mattes = Mattes::default();
    for _ in 0..MAX_STORED_MATTES {
        mattes.push(MatteKind::Sky, Image { width: 1, height: 1, data: vec![255] });
    }
    let info = SourceInfo { mattes: Some(std::sync::Arc::new(mattes)), ..Default::default() };
    let bytes = encode(&img, Some(&info)).unwrap();
    assert!(decode(&bytes).unwrap().2.is_some_and(|i| i.mattes.is_some()));

    // the encoder refuses a 65th matte, so add one to the stored tail by hand
    let nl = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let mut head: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..nl]).unwrap();
    let tail_len = usize::try_from(head["tail"].as_u64().unwrap()).unwrap();
    let tail = &bytes[bytes.len() - tail_len..];
    let n = u32::from_le_bytes(tail[..4].try_into().unwrap()) as usize;
    let mut facts: serde_json::Value = serde_json::from_slice(&tail[4..4 + n]).unwrap();
    let kind = facts["mattes"][0]["kind"].clone();
    facts["mattes"].as_array_mut().unwrap().push(serde_json::json!({ "kind": kind, "w": 1, "h": 1, "len": 1 }));
    let facts = facts.to_string().into_bytes();
    let mut new_tail = u32::try_from(facts.len()).unwrap().to_le_bytes().to_vec();
    new_tail.extend_from_slice(&facts);
    new_tail.extend_from_slice(&tail[4 + n..]);
    new_tail.push(255);
    head["tail"] = serde_json::json!(new_tail.len());
    let mut over = MAGIC.to_vec();
    over.extend_from_slice(head.to_string().as_bytes());
    over.extend_from_slice(&bytes[nl..bytes.len() - tail_len]);
    over.extend_from_slice(&new_tail);
    assert!(decode(&over).is_err(), "a tail with more than the limit of mattes is not trusted");
}

#[test]
fn local_cleanup_retains_incompatible_legacy_proxy_records() {
    use lightcraft_catalog::{MediaKind, Op, PhotoId, Source};
    for age_based in [false, true] {
        for sharded in [false, true] {
            let dir = temp(&format!("local-retain-{age_based}-{sharded}"));
            let mut s = crate::Session::new();
            s.source = crate::LibrarySource::Missing;
            s.clock = Box::new(|| "2030-01-01T00:00:00".into());
            s.media.smart_dir = Some(dir.join("proxies"));
            for id in [PhotoId(1), PhotoId(2)] {
                let name = format!("missing-{}.orf", id.0);
                let mut photo = Photo::new(id, Source::File { path: dir.join(&name).to_string_lossy().into() }, &name, "ORF", 8, 8, "");
                photo.kind = MediaKind::Raw;
                photo.local = true;
                photo.set_local_baseline();
                s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            }
            s.catalog.apply(Op::SetBrowsed { folder: dir.to_string_lossy().into(), at: Some("2000-01-01T00:00:00".into()) }).unwrap();
            let photo = s.catalog.photo(PhotoId(1)).unwrap();
            let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(photo)).finish();
            let name = format!("{:032x}.lcsp", hash.0);
            let proxies = s.media.smart_dir.as_ref().unwrap();
            let legacy = if sharded { shard(proxies, &name) } else { proxies.join(&name) };
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), None).unwrap();
            std::fs::write(&legacy, &bytes).unwrap();
            assert!(PreviewPath::new(proxies, photo).load_with_path().is_err(), "unknown raw facts are not usable");
            assert!(s.selection.ids.is_empty() && s.selection.active.is_none() && s.undo.is_empty());
            if age_based {
                assert_eq!(s.forget_local(false, Some(30)).evict, vec![PhotoId(2)]);
            } else {
                assert_eq!(s.forget_gone_from(&dir.to_string_lossy(), false, &[]), 1);
            }
            assert!(s.catalog.photo(PhotoId(1)).is_some(), "the only remaining image keeps its Local record");
            assert!(s.catalog.photo(PhotoId(2)).is_none(), "an otherwise identical unheld record is forgotten");
            assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn a_hostile_facts_length_cannot_establish_raw_compatibility() {
    use lightcraft_catalog::{MediaKind, PhotoId, Source};
    let dir = crate::tests::TestDir::new("facts-length");
    let mut photo = Photo::new(PhotoId(1), Source::File { path: dir.join("missing.dng").to_string_lossy().into() }, "missing.dng", "DNG", 8, 8, "");
    photo.kind = MediaKind::Raw;
    let path = sharded_file_path(&dir, &photo);
    let mut bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), Some(&SourceInfo { raw: true, ..Default::default() })).unwrap();
    let end = MAGIC.len() + bytes[MAGIC.len()..].iter().position(|b| *b == b'\n').unwrap();
    let header: serde_json::Value = serde_json::from_slice(&bytes[MAGIC.len()..end]).unwrap();
    let tail = bytes.len() - header["tail"].as_u64().unwrap() as usize;
    bytes[tail..tail + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert!(is_valid(&path), "the JPEG framing remains complete");
    assert!(decode(&bytes).is_err());
    assert!(PreviewPath::new(&dir, &photo).load_with_path().is_err());
}

#[test]
fn sensor_orf_legacy_files_are_retained_without_reusing_withdrawn_pixels() {
    use lightcraft_catalog::{MediaKind, PhotoId, Source};
    for sensor in [false, true] {
        for flat in [false, true] {
            let dir = temp(&format!("orf-legacy-writer-{sensor}-{flat}"));
            let mut photo =
                Photo::new(PhotoId(1), Source::File { path: dir.join("offline.orf").to_string_lossy().into() }, "offline.orf", "ORF", 8, 8, "");
            photo.kind = MediaKind::Raw;
            photo.preview_only = (!sensor).then(|| "old decoder".into());
            let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&photo)).finish();
            let name = format!("{:032x}.lcsp", hash.0);
            let legacy = if flat { dir.join(&name) } else { shard(&dir, &name) };
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            let info = SourceInfo { raw: sensor, ..Default::default() };
            let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), Some(&info)).unwrap();
            std::fs::write(&legacy, &bytes).unwrap();
            assert!(PreviewPath::new(&dir, &photo).candidates().contains(&legacy), "retention inventories every old file");
            assert_eq!(file_path(&dir, &photo), legacy);
            let mut media = crate::media::MediaCache::default();
            media.smart_dir = Some(dir.clone());
            let source = media.source_ref(&photo, crate::media::SourceLevel::Preview).load_source();
            assert_eq!(source.is_ok(), !sensor, "raw=true cannot prove which old ORF decoder wrote the pixels");
            assert_eq!(media.smart_availability.exists(&dir, &photo), !sensor);
            if let Err(error) = source {
                assert!(error.contains("reconnect") && error.contains("Build Smart Previews"), "{error}");
            }
            assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
            let current = sharded_file_path(&dir, &photo);
            std::fs::create_dir_all(current.parent().unwrap()).unwrap();
            std::fs::write(&current, &bytes).unwrap();
            let source = media.source_ref(&photo, crate::media::SourceLevel::Preview).load_source().unwrap();
            assert_eq!(source.info.unwrap().raw, sensor, "this decoder's explicit identity remains usable offline");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn orf_render_identity_excludes_the_withdrawn_decoder_without_changing_content() {
    use lightcraft_catalog::{MediaKind, PhotoId, Source};
    let mut photo = Photo::new(PhotoId(1), Source::File { path: "sensor.orf".into() }, "sensor.orf", "ORF", 8, 8, "");
    photo.kind = MediaKind::Raw;
    let old = lightcraft_preview::Hasher128::new().str("orf-withdrawal-v1").u64(0).finish();
    let old = ((old.0 as u64) ^ ((old.0 >> 64) as u64)) | 1;
    assert_ne!(crate::media::decoder_key(&photo), old);
    let content = crate::media::content_key(&photo);
    let sensor = crate::media::decoder_key(&photo);
    photo.preview_only = Some("previous decoder".into());
    assert_ne!(crate::media::decoder_key(&photo), sensor);
    assert_eq!(crate::media::content_key(&photo), content);
}

#[test]
fn review_retention_only_orf_proxy_does_not_hide_a_reconnected_original() {
    use lightcraft_catalog::{MediaKind, PhotoId, Source};
    let dir = temp("orf-reconnected-retention");
    let original = dir.join("original.orf");
    std::fs::write(&original, b"reconnected original").unwrap();
    let mut photo = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, "original.orf", "ORF", 8, 8, "");
    photo.kind = MediaKind::Raw;
    let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&photo)).finish();
    let legacy = dir.join(format!("{:032x}.lcsp", hash.0));
    let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), Some(&SourceInfo { raw: true, ..Default::default() })).unwrap();
    std::fs::write(&legacy, &bytes).unwrap();
    let mut media = crate::media::MediaCache::default();
    media.smart_dir = Some(dir.clone());
    let stale = original.to_string_lossy().to_string();
    media.availability.set_probe(Arc::new(move |p| p != stale && std::path::Path::new(p).exists()));
    media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::filled(8, 8, [0.4; 3]), SourceInfo { raw: true, ..Default::default() }))));
    let source = media.source_ref(&photo, crate::media::SourceLevel::Preview).load_source().unwrap();
    assert!(!source.from_proxy && source.info.unwrap().raw);
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes, "retention still preserves the old writer's file");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn followup_incompatible_dng_proxy_does_not_hide_a_reconnected_original() {
    reconnected_dng_proxy(false);
}

#[test]
fn followup_compatible_dng_proxy_keeps_the_offline_smart_route() {
    reconnected_dng_proxy(true);
}

fn reconnected_dng_proxy(compatible: bool) {
    use lightcraft_catalog::{MediaKind, PhotoId, Source};
    let dir = temp(&format!("dng-reconnected-compatibility-{compatible}"));
    let original = dir.join("original.dng");
    std::fs::write(&original, b"reconnected original").unwrap();
    let mut photo = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, "original.dng", "DNG", 8, 8, "");
    photo.kind = MediaKind::Raw;
    let hash = lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&photo)).finish();
    let legacy = dir.join(format!("{:032x}.lcsp", hash.0));
    let bytes = encode(&Rgb32f::filled(8, 8, [0.2; 3]), Some(&SourceInfo { raw: compatible, ..Default::default() })).unwrap();
    std::fs::write(&legacy, &bytes).unwrap();
    let mut media = crate::media::MediaCache::default();
    media.smart_dir = Some(dir.clone());
    let stale = original.to_string_lossy().to_string();
    media.availability.set_probe(Arc::new(move |p| p != stale && std::path::Path::new(p).exists()));
    media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::filled(8, 8, [0.4; 3]), SourceInfo { raw: true, ..Default::default() }))));
    let route = media.source_ref(&photo, crate::media::SourceLevel::Preview);
    assert_eq!(matches!(&route, crate::media::SourceRef::Smart { .. }), compatible);
    let source = route.load_source().unwrap();
    assert_eq!(source.from_proxy, compatible);
    assert!(source.info.unwrap().raw);
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes, "routing does not discard retained data");
    std::fs::remove_dir_all(dir).unwrap();
}

thread_local! {
    /// Runs in [`restore`] just before a preview set aside is put back under `name` (a test hook).
    pub(super) static BEFORE_RESTORE: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
    /// Runs in [`recover`] after the preview set aside is checked, before the name is (a test hook).
    pub(super) static BEFORE_NAME_CHECK: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
    /// Runs when a preview's header is read through a file already opened; its error is the read's (a test hook).
    pub(super) static READ_FAULT: std::cell::Cell<Option<fn(&Path) -> std::io::Result<()>>> = const { std::cell::Cell::new(None) };
}

/// Move into a folder whose same-named preview opens but then can't be read (a failing drive or
/// share): it may be complete, so neither file is replaced and the failure is reported; once it reads
/// as damaged, it is replaced (review of #6896).
#[test]
fn move_never_replaces_a_destination_that_fails_while_read() {
    let base = temp("move-read-fault");
    let (a, b) = (base.join("a"), base.join("b"));
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(b.join("a1")).unwrap();
    let (src, dst) = (a.join("a1").join(name), b.join("a1").join(name));
    let ours = [MAGIC, b"old"].concat();
    let there = [MAGIC, b"damaged"].concat();
    std::fs::write(&src, &ours).unwrap();
    std::fs::write(&dst, &there).unwrap();
    // only the destination (in `b`) fails: the old preview is read as usual
    READ_FAULT.with(|hook| {
        hook.set(Some(|path: &Path| if path.components().any(|c| c.as_os_str() == "b") { Err(std::io::Error::other("read failed")) } else { Ok(()) }))
    });
    let (done, failed) = migrate(&a, &b, Existing::Move);
    READ_FAULT.with(|hook| hook.set(None));
    assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
    assert!(failed[0].contains("read failed"), "the read error is said: {failed:?}");
    assert_eq!(std::fs::read(&src).unwrap(), ours, "the old preview is kept");
    assert_eq!(std::fs::read(&dst).unwrap(), there, "the destination is kept");
    assert!(scan(&a).1.is_empty(), "nothing left aside");
    // read to the end and found damaged: replaced as before
    assert_eq!(migrate(&a, &b, Existing::Move), (1, Vec::new()));
    assert_eq!(std::fs::read(&dst).unwrap(), ours);
    let _ = std::fs::remove_dir_all(&base);
}

/// A root `.lcsp` file not named as a smart preview is not ours, whatever it holds: it is not
/// counted, and Move and Delete never move, set aside or delete it.
#[test]
fn a_file_not_named_as_a_preview_is_never_set_aside() {
    let base = temp("not-named");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let complete = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    for (what, theirs) in [(Existing::Discard, b"theirs".to_vec()), (Existing::Move, complete.clone())] {
        std::fs::write(a.join("notes.lcsp"), &complete).unwrap();
        std::fs::write(b.join("notes.lcsp"), &theirs).unwrap();
        assert_eq!(stats(&a).0, 0, "{what:?}");
        assert_eq!(migrate(&a, &b, what), (0, Vec::new()), "{what:?}");
        assert_eq!(std::fs::read(a.join("notes.lcsp")).unwrap(), complete, "{what:?}");
        assert_eq!(std::fs::read(b.join("notes.lcsp")).unwrap(), theirs, "{what:?}");
        assert!(!a.join(format!("notes.lcsp{ASIDE}")).exists(), "{what:?}: nothing renamed aside");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The proof finds the destination unreadable and then can't put the preview back (another session
/// published its name meanwhile): both errors are reported, naming where the preview is kept.
#[cfg(unix)]
#[test]
fn a_failed_put_back_is_reported_with_the_earlier_error() {
    let base = temp("put-back");
    let (a, b) = (base.join("a"), base.join("b"));
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(b.join("a1")).unwrap();
    let src = a.join("a1").join(name);
    std::fs::write(&src, ours(b"preview")).unwrap();
    let _listener = bind_socket(&b.join("a1").join(name));
    let open_err = crate::read_file::open_regular(b.join("a1").join(name)).unwrap_err().to_string();
    BEFORE_RESTORE.with(|hook| hook.set(Some(|name: &Path| std::fs::write(name, b"newer").unwrap())));
    let (done, failed) = migrate(&a, &b, Existing::Discard);
    BEFORE_RESTORE.with(|hook| hook.set(None));
    let mut aside = src.as_os_str().to_owned();
    aside.push(ASIDE);
    let aside = PathBuf::from(aside);
    assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
    assert!(failed[0].contains(&open_err), "the destination's error is said: {failed:?}");
    assert!(failed[0].contains(&aside.display().to_string()), "where the preview is kept is said: {failed:?}");
    assert_eq!(std::fs::read(&aside).unwrap(), ours(b"preview"));
    assert_eq!(std::fs::read(&src).unwrap(), b"newer");
    let _ = std::fs::remove_dir_all(&base);
}

/// A root file named like a preview set aside but not one (another name, or not a smart preview) is
/// never renamed or removed; a flat preview set aside is put back (review of #6896).
#[test]
fn only_owned_flat_previews_set_aside_are_recovered() {
    let base = temp("aside-flat");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let notes = a.join("notes.lcsp.aside");
    let foreign = a.join("d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4.lcsp.aside");
    std::fs::write(&notes, [MAGIC, b"not ours"].concat()).unwrap();
    std::fs::write(&foreign, b"not a preview").unwrap();
    let name = "e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5.lcsp";
    std::fs::write(a.join(format!("{name}{ASIDE}")), [MAGIC, b"cut short"].concat()).unwrap();
    // the foreign file under a name set aside stays, and is reported each time
    let (done, failed) = migrate(&a, &b, Existing::Leave);
    assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
    assert!(failed[0].contains("d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4.lcsp.aside"), "{failed:?}");
    assert_eq!(std::fs::read(a.join(name)).unwrap(), [MAGIC, b"cut short"].concat(), "ours is put back");
    let (done, failed) = migrate(&a, &b, Existing::Discard);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(done, 1, "only our preview is deleted");
    assert_eq!(std::fs::read(&notes).unwrap(), [MAGIC, b"not ours"].concat());
    assert_eq!(std::fs::read(&foreign).unwrap(), b"not a preview");
    assert!(!a.join("notes.lcsp").exists() && !a.join("d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4.lcsp").exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// Move into a folder whose same-named entry can't be opened (no permission, a FIFO, a socket):
/// that may be the preview itself, so neither file is replaced and the failure is reported.
#[cfg(unix)]
#[test]
fn move_never_replaces_a_destination_it_cannot_open() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let base = temp("move-unreadable");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // the destinations sit where Move puts these previews: in the shard of their name
    for shard in ["11", "22", "44"] {
        std::fs::create_dir_all(b.join(shard)).unwrap();
    }
    let at = |name: &str| b.join(&name[..2]).join(name);
    let mut names = vec![flat('2')];
    let _listener = bind_socket(&at(&flat('2')));
    if std::process::Command::new("mkfifo").arg(at(&flat('4'))).status().is_ok_and(|s| s.success()) {
        names.push(flat('4'));
    }
    let locked = at(&flat('1'));
    std::fs::write(&locked, b"other account").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // a privileged user reads the locked file anyway (not ours: kept and reported, tested elsewhere)
    if std::fs::File::open(&locked).is_err() {
        names.push(flat('1'));
    }
    for name in &names {
        std::fs::write(a.join(name), ours(b"preview")).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (from, to) = (a.clone(), b.clone());
    std::thread::spawn(move || tx.send(migrate(&from, &to, Existing::Move)));
    let (done, failed) = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("migrate never waits on a FIFO");
    assert_eq!((done, failed.len()), (0, names.len()), "{failed:?}");
    for name in &names {
        assert_eq!(std::fs::read(a.join(name)).unwrap(), ours(b"preview"), "{name} kept under its name");
    }
    assert!(std::fs::symlink_metadata(at(&flat('2'))).unwrap().file_type().is_socket());
    if names.contains(&flat('4')) {
        assert!(std::fs::symlink_metadata(at(&flat('4'))).unwrap().file_type().is_fifo());
    }
    if names.contains(&flat('1')) {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::read(&locked).unwrap(), b"other account");
    }
    assert!(scan(&a).1.is_empty(), "nothing left aside");
    let _ = std::fs::remove_dir_all(&base);
}

/// Another session publishes the preview while it is set aside: putting it back never replaces the
/// newer file; the older one stays aside and the failure is reported (review of #6896).
#[test]
fn a_preview_published_while_one_is_aside_is_never_replaced() {
    let base = temp("aside-race");
    let from = base.join("from");
    std::fs::create_dir_all(from.join("sub")).unwrap();
    std::fs::create_dir_all(from.join("a1")).unwrap();
    let src = from.join("a1").join("a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp");
    std::fs::write(&src, ours(b"older")).unwrap();
    BEFORE_RESTORE.with(|hook| hook.set(Some(|name: &Path| std::fs::write(name, b"newer").unwrap())));
    // the same folder by another name: the probe finds the preview gone, so it is put back
    let (done, failed) = migrate(&from, &from.join("sub").join(".."), Existing::Discard);
    BEFORE_RESTORE.with(|hook| hook.set(None));
    assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
    assert_eq!(std::fs::read(&src).unwrap(), b"newer", "the newer preview is kept");
    let (_, aside) = scan(&from);
    assert_eq!(aside.len(), 1);
    assert_eq!(std::fs::read(&aside[0]).unwrap(), ours(b"older"), "the older one is kept aside");
    let _ = std::fs::remove_dir_all(&base);
}

/// A crash during recovery leaves the name of a preview set aside taken: by our reservation (the
/// fallback without hard links claims the name with [`MAGIC`] before the rename), or by the preview itself (after
/// the hard link, before the aside name is removed). The next change of folder finishes the
/// recovery: the complete preview ends up under its name and moves, nothing stays aside, and the
/// reservation never moves in its place (review of #6896).
#[test]
fn recovery_interrupted_by_a_crash_is_finished_by_the_next_change_of_folder() {
    let good = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for (case, hard_links) in [("placeholder", false), ("same file", true)] {
        let base = temp(&format!("aside-crash-{hard_links}"));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(a.join("a1")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let aside = a.join("a1").join(format!("{name}{ASIDE}"));
        std::fs::write(&aside, &good).unwrap();
        if hard_links {
            std::fs::hard_link(&aside, a.join("a1").join(name)).unwrap();
        } else {
            std::fs::write(a.join("a1").join(name), MAGIC).unwrap();
        }
        let _no_links = (!hard_links).then(lightcraft_catalog::safe_file::without_hard_links);
        let roots = crate::file_access::AutomationRoots::new(Some(&base), Some(&base)).unwrap().unwrap();
        assert_eq!(crate::file_access::confine(Some(&roots), || migrate(&a, &b, Existing::Leave)), (0, Vec::new()), "{case}");
        assert_eq!(std::fs::read(a.join("a1").join(name)).unwrap(), good, "{case}: the preview is under its name");
        assert!(scan(&a).1.is_empty(), "{case}: nothing left aside");
        assert_eq!(crate::file_access::confine(Some(&roots), || migrate(&a, &b, Existing::Move)), (1, Vec::new()), "{case}");
        assert_eq!(std::fs::read(b.join("a1").join(name)).unwrap(), good, "{case}: the complete preview moved");
        assert!(scan(&a).1.is_empty(), "{case}: nothing left aside");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A name taken by a complete preview keeps it, and the copy set aside goes; a damaged preview set
/// aside never replaces a damaged one under the name, and is reported instead (review of #6896).
#[test]
fn a_name_taken_again_is_kept_and_the_aside_copy_settled() {
    let library = lightcraft_scenes::demo_library();
    let (newer, older) = (encode(&library[0].render(64, 40), None).unwrap(), encode(&library[1].render(64, 40), None).unwrap());
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    let base = temp("aside-taken");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
    std::fs::write(&aside, &older).unwrap();
    std::fs::write(&there, &newer).unwrap();
    assert_eq!(migrate(&a, &b, Existing::Leave), (0, Vec::new()));
    assert_eq!(std::fs::read(&there).unwrap(), newer, "the complete preview under the name is kept");
    assert!(scan(&a).1.is_empty(), "the spare copy set aside is gone");
    // both damaged: neither is taken for the other, both stay and the failure is reported
    let damaged = [MAGIC, b"cut short"].concat();
    std::fs::write(&aside, &damaged).unwrap();
    std::fs::write(&there, MAGIC).unwrap();
    let (done, failed) = migrate(&a, &b, Existing::Leave);
    assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
    assert_eq!((std::fs::read(&aside).unwrap(), std::fs::read(&there).unwrap()), (damaged, MAGIC.to_vec()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A complete preview another session publishes under the name while recovery checks the one set
/// aside is kept, not replaced by the older one (review of #6896).
#[test]
fn a_preview_published_during_recovery_is_kept() {
    let library = lightcraft_scenes::demo_library();
    let older = encode(&library[1].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    let base = temp("aside-publish");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
    std::fs::write(&aside, &older).unwrap();
    std::fs::write(&there, b"").unwrap();
    BEFORE_NAME_CHECK.with(|hook| {
        hook.set(Some(|name: &Path| std::fs::write(name, encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap()).unwrap()))
    });
    let result = migrate(&a, &b, Existing::Leave);
    BEFORE_NAME_CHECK.with(|hook| hook.set(None));
    assert_eq!(result, (0, Vec::new()));
    assert_ne!(std::fs::read(&there).unwrap(), older, "the preview published meanwhile is kept");
    assert!(is_valid(&there));
    assert!(scan(&a).1.is_empty(), "the spare copy set aside is gone");
    let _ = std::fs::remove_dir_all(&base);
}

/// A complete preview under the name that can't be read is never replaced by the one set aside:
/// both stay and the failure is reported (review of #6896).
#[cfg(unix)]
#[test]
fn an_unreadable_name_is_never_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let library = lightcraft_scenes::demo_library();
    let (newer, older) = (encode(&library[0].render(64, 40), None).unwrap(), encode(&library[1].render(64, 40), None).unwrap());
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    let base = temp("aside-unreadable");
    let (a, b) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
    std::fs::write(&aside, &older).unwrap();
    std::fs::write(&there, &newer).unwrap();
    std::fs::set_permissions(&there, std::fs::Permissions::from_mode(0o000)).unwrap();
    // a privileged user opens it anyway: nothing to check then
    if std::fs::File::open(&there).is_err() {
        let (done, failed) = migrate(&a, &b, Existing::Leave);
        assert_eq!((done, failed.len()), (0, 1), "{failed:?}");
        std::fs::set_permissions(&there, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::read(&there).unwrap(), newer, "the preview under the name is kept");
        assert_eq!(std::fs::read(&aside).unwrap(), older, "the one set aside stays");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// Files at a preview's name that are not ours: readable data, data shorter than [`MAGIC`] that
/// is no part of it (it begins as [`MAGIC`] does, then differs), a link to a preview of ours, a folder. None of them is ever replaced, moved or deleted.
fn foreign(at: &Path, what: usize) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    match what {
        0 => std::fs::write(at, b"theirs").unwrap(),
        1 => std::fs::write(at, b"LCX").unwrap(),
        #[cfg(unix)]
        2 => {
            let target = at.with_extension("target");
            std::fs::write(&target, ours(b"linked")).unwrap();
            std::os::unix::fs::symlink(&target, at).unwrap();
        }
        _ => std::fs::create_dir(at).unwrap(),
    }
}

/// What [`foreign`] put at `at` is still there, unchanged.
fn foreign_kept(at: &Path, what: usize) -> bool {
    let Ok(status) = std::fs::symlink_metadata(at) else { return false };
    match what {
        0 => std::fs::read(at).is_ok_and(|b| b == b"theirs"),
        1 => status.is_file() && std::fs::read(at).is_ok_and(|b| b == b"LCX"),
        2 => status.file_type().is_symlink() && std::fs::read(at).is_ok_and(|b| b == ours(b"linked")),
        _ => status.is_dir(),
    }
}

const FOREIGN: usize = if cfg!(unix) { 4 } else { 3 };
fn foreign_kinds() -> impl Iterator<Item = usize> {
    (0..FOREIGN).map(|i| if !cfg!(unix) && i >= 2 { i + 1 } else { i })
}

/// Recovery finds a file that is not ours under the name of a complete preview set aside: it is
/// never replaced or touched, whatever is chosen, and it is reported. With Leave the preview stays
/// aside; Move takes it to the new folder under its name, and Delete removes it (review of #6896).
#[test]
fn recovery_never_replaces_a_file_that_is_not_ours() {
    let good = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for what in foreign_kinds() {
        for existing in [Existing::Leave, Existing::Move, Existing::Discard] {
            let base = temp(&format!("recover-foreign-{what}-{existing:?}"));
            let (a, b) = (base.join("a"), base.join("b"));
            std::fs::create_dir_all(&b).unwrap();
            let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
            foreign(&there, what);
            std::fs::write(&aside, &good).unwrap();
            let (done, failed) = migrate(&a, &b, existing);
            assert!(foreign_kept(&there, what), "{what} {existing:?}: the file at the name is kept");
            let moved = std::fs::read(b.join("a1").join(name)).ok();
            if existing == Existing::Leave {
                assert_eq!((done, failed.len()), (0, 1), "{what}: {failed:?}");
                assert!(failed[0].contains(&aside.display().to_string()), "{what}: the collision is reported: {failed:?}");
                assert_eq!(std::fs::read(&aside).unwrap(), good, "{what}: the preview set aside is kept");
            } else {
                // Move and Delete also find the file at the name as a preview when it is a regular file
                let seen = usize::from(what < 2);
                assert_eq!((done, failed.len()), (1, seen), "{what} {existing:?}: {failed:?}");
                assert!(failed.iter().all(|f| f.contains(&there.display().to_string())), "{what}: {failed:?}");
                assert!(scan(&a).1.is_empty(), "{what} {existing:?}: nothing of ours stays aside");
            }
            assert_eq!(moved, (existing == Existing::Move).then(|| good.clone()), "{what} {existing:?}");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}

/// A preview set aside that can't go back is proved a second copy like any other (it is set aside
/// once more for that), and one a crash left set aside twice is found and put back under its name.
#[test]
fn a_preview_set_aside_twice_is_ours_and_goes_back() {
    let good = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    let base = temp("aside-twice");
    let (a, b) = (base.join("a"), base.join("b"));
    let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
    foreign(&there, 0);
    std::fs::write(&aside, &good).unwrap();
    std::fs::create_dir_all(b.join("a1")).unwrap();
    std::fs::write(b.join("a1").join(name), &good).unwrap();
    let (done, failed) = migrate(&a, &b, Existing::Move);
    assert_eq!((done, failed.len()), (1, 1), "the complete copy there proves it; the file not ours is reported: {failed:?}");
    assert!(foreign_kept(&there, 0));
    assert_eq!(scan(&a).1, Vec::<PathBuf>::new(), "nothing of ours stays aside");
    assert_eq!(std::fs::read(b.join("a1").join(name)).unwrap(), good);
    // what a crash inside that proof leaves
    std::fs::remove_file(&there).unwrap();
    let twice = a.join("a1").join(format!("{name}{ASIDE}{ASIDE}"));
    std::fs::write(&twice, &good).unwrap();
    assert_eq!(stats(&a).0, 1, "counted");
    assert_eq!(migrate(&a, &b, Existing::Leave), (0, Vec::new()));
    assert_eq!(std::fs::read(&there).unwrap(), good, "put back under its name");
    assert!(!twice.exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// Move finds a file that is not ours where the preview goes: it is never replaced, the preview
/// stays in the old folder, and the collision is reported (review of #6896).
#[test]
fn move_never_replaces_a_file_that_is_not_ours() {
    let good = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for what in foreign_kinds() {
        for src_bytes in [good.clone(), ours(b"cut short")] {
            let base = temp(&format!("move-foreign-{what}"));
            let (a, b) = (base.join("a"), base.join("b"));
            let (src, dst) = (a.join("a1").join(name), b.join("a1").join(name));
            std::fs::create_dir_all(a.join("a1")).unwrap();
            std::fs::write(&src, &src_bytes).unwrap();
            foreign(&dst, what);
            let (done, failed) = migrate(&a, &b, Existing::Move);
            assert_eq!((done, failed.len()), (0, 1), "{what}: {failed:?}");
            assert!(foreign_kept(&dst, what), "{what}: the file at the destination is kept");
            assert_eq!(std::fs::read(&src).unwrap(), src_bytes, "{what}: the preview stays where it was");
            assert!(scan(&a).1.is_empty(), "{what}: nothing left aside");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}

/// A file under a preview's name in the old folder that is not ours is never moved or deleted, and
/// it is reported; a file not ours under the name a preview is set aside by keeps that preview in
/// place too (review of #6896).
#[test]
fn move_and_delete_never_touch_a_file_that_is_not_ours() {
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for existing in [Existing::Move, Existing::Discard] {
        // (a link or a folder under a preview's name is never even counted as a preview)
        for what in [0, 1] {
            let base = temp(&format!("src-foreign-{what}"));
            let (a, b) = (base.join("a"), base.join("b"));
            std::fs::create_dir_all(&b).unwrap();
            let src = a.join("a1").join(name);
            foreign(&src, what);
            let (done, failed) = migrate(&a, &b, existing);
            assert_eq!((done, failed.len()), (0, 1), "{existing:?} {what}: {failed:?}");
            assert!(foreign_kept(&src, what), "{existing:?} {what}: kept in the old folder");
            assert!(std::fs::symlink_metadata(b.join("a1").join(name)).is_err(), "{existing:?} {what}: nothing moved");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
    // the aside name of a preview with a second copy is taken by a file not ours: both stay
    let base = temp("aside-foreign");
    let (a, b) = (base.join("a"), base.join("b"));
    let (src, aside) = (a.join("a1").join(name), a.join("a1").join(format!("{name}{ASIDE}")));
    std::fs::create_dir_all(a.join("a1")).unwrap();
    std::fs::create_dir_all(b.join("a1")).unwrap();
    std::fs::write(&src, ours(b"preview")).unwrap();
    std::fs::write(b.join("a1").join(name), ours(b"copy")).unwrap();
    std::fs::write(&aside, b"theirs").unwrap();
    let (done, failed) = migrate(&a, &b, Existing::Discard);
    assert_eq!((done, failed.len()), (0, 2), "{failed:?}");
    assert_eq!((std::fs::read(&src).unwrap(), std::fs::read(&aside).unwrap()), (ours(b"preview"), b"theirs".to_vec()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A preview of ours cut short before the end of [`MAGIC`] (empty included), as a write in place by
/// an older build, its copy across drives or a reservation interrupted by a crash leaves it: it is
/// ours and damaged, so Move moves it, Delete removes it, a complete preview replaces it at the
/// destination and in recovery, and set aside it goes back under its name. Never reported as a
/// file that is not ours (review of #6934).
#[test]
fn our_previews_cut_short_inside_the_magic_are_ours() {
    let good = encode(&lightcraft_scenes::demo_library()[0].render(64, 40), None).unwrap();
    let name = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.lcsp";
    for len in [0, 3, MAGIC.len() - 1] {
        let short = &MAGIC[..len];
        // the source in the old folder: moved, or removed
        for existing in [Existing::Move, Existing::Discard] {
            let base = temp(&format!("short-src-{len}-{existing:?}"));
            let (a, b) = (base.join("a"), base.join("b"));
            let (src, dst) = (a.join("a1").join(name), b.join("a1").join(name));
            std::fs::create_dir_all(a.join("a1")).unwrap();
            std::fs::create_dir_all(&b).unwrap();
            std::fs::write(&src, short).unwrap();
            assert_eq!(stats(&a).0, 1, "{len}: counted");
            assert_eq!(migrate(&a, &b, existing), (1, Vec::new()), "{len} {existing:?}");
            assert!(std::fs::symlink_metadata(&src).is_err(), "{len} {existing:?}: gone from the old folder");
            assert_eq!(stats(&a).0, 0, "{len} {existing:?}");
            let moved = std::fs::read(&dst).ok();
            assert_eq!(moved.as_deref(), (existing == Existing::Move).then_some(short), "{len} {existing:?}");
            let _ = std::fs::remove_dir_all(&base);
        }
        // at the destination: a complete preview replaces it
        let base = temp(&format!("short-dst-{len}"));
        let (a, b) = (base.join("a"), base.join("b"));
        let (src, dst) = (a.join("a1").join(name), b.join("a1").join(name));
        std::fs::create_dir_all(a.join("a1")).unwrap();
        std::fs::create_dir_all(b.join("a1")).unwrap();
        std::fs::write(&src, &good).unwrap();
        std::fs::write(&dst, short).unwrap();
        assert_eq!(migrate(&a, &b, Existing::Move), (1, Vec::new()), "{len}: destination");
        assert_eq!(std::fs::read(&dst).unwrap(), good, "{len}: the complete preview replaced it");
        assert!(std::fs::symlink_metadata(&src).is_err(), "{len}: moved");
        let _ = std::fs::remove_dir_all(&base);
        // under the name recovery wants: the complete preview set aside replaces it
        let base = temp(&format!("short-name-{len}"));
        let (a, b) = (base.join("a"), base.join("b"));
        let (aside, there) = (a.join("a1").join(format!("{name}{ASIDE}")), a.join("a1").join(name));
        std::fs::create_dir_all(a.join("a1")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(&aside, &good).unwrap();
        std::fs::write(&there, short).unwrap();
        assert_eq!(migrate(&a, &b, Existing::Leave), (0, Vec::new()), "{len}: recovery");
        assert_eq!(std::fs::read(&there).unwrap(), good, "{len}: the preview is back under its name");
        assert!(scan(&a).1.is_empty(), "{len}: nothing left aside");
        // set aside itself: it goes back under its free name, then moves
        std::fs::remove_file(&there).unwrap();
        std::fs::write(&aside, short).unwrap();
        assert_eq!(migrate(&a, &b, Existing::Move), (1, Vec::new()), "{len}: aside");
        assert!(scan(&a).1.is_empty() && stats(&a).0 == 0, "{len}: nothing left in the old folder");
        assert_eq!(std::fs::read(b.join("a1").join(name)).unwrap(), short, "{len}: moved");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Leave keeps an old folder outside the read root and reports no failure; Move still refuses it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn leave_with_an_unreadable_old_folder_reports_nothing() {
    use crate::file_access::{AutomationRoots, confine};
    let base = temp("leave-outside");
    let (root, outside) = (base.join("root"), base.join("outside"));
    let (old, new) = (outside.join("old"), root.join("new"));
    std::fs::create_dir_all(old.join("ab")).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    let name = format!("ab{}.lcsp", "0".repeat(30));
    std::fs::write(old.join("ab").join(&name), ours(b"kept")).unwrap();
    let roots = AutomationRoots::new(Some(&root), Some(&root)).unwrap().unwrap();

    let (moved, failed) = confine(Some(&roots), || migrate(&old, &new, Existing::Leave));
    assert_eq!((moved, failed.len()), (0, 0), "{failed:?}");
    assert_eq!(std::fs::read(old.join("ab").join(&name)).unwrap(), ours(b"kept"), "the preview is unchanged");

    let (moved, failed) = confine(Some(&roots), || migrate(&old, &new, Existing::Move));
    assert_eq!(moved, 0);
    assert_eq!(failed.len(), 1, "{failed:?}");
    let _ = std::fs::remove_dir_all(&base);
}
