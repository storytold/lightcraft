//! Local-network sync between two sessions on this computer: pairing by compared codes, syncing what a
//! library shares over the encrypted channel (and nothing else), a photo's file following when the other
//! computer takes originals, and a forgotten computer refused.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::channel;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::Session;
use lightcraft_peer::keystore::MemKeyStore;
use serde_json::{Value, json};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-peer-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A session on library `name` in `root`, with a key of its own and listening only on this computer.
fn computer(root: &Path, name: &str) -> Session {
    let mut s = Session::new().with_fs();
    s.peers.configure(Arc::new(MemKeyStore::default()), root.join(format!("{name}-peers.json")), "127.0.0.1:0");
    s.open_library(root.join(name), false).unwrap();
    s.execute("peer.setName", &json!({"name": name})).unwrap();
    s
}

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    let r = s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"));
    let _ = s.persist();
    r
}

fn jpeg(path: &Path, shade: u8) {
    let img = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, shade, 255]);
    std::fs::write(
        path,
        lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap(),
    )
    .unwrap();
}

/// Put `ids` in a new album `name` shared with the other computers.
fn share(s: &mut Session, name: &str, ids: &[PhotoId]) {
    let album = run(s, "album.create", json!({"name": name}))["id"].as_u64().unwrap();
    run(s, "album.addPhotos", json!({"id": album, "ids": ids.iter().map(|p| p.0).collect::<Vec<_>>()}));
    let r = run(s, "album.setShared", json!({"id": album, "shared": true}));
    assert_eq!(r["photos"], json!(ids.len()), "{r}");
}

/// Pair `a` (the one that asks) with `b` (open for pairing): both owners see the same code and accept.
fn pair(mut a: Session, mut b: Session) -> (Session, Session) {
    let port = run(&mut b, "peer.visible", json!({"on": true}))["port"].as_u64().unwrap();
    let (tx, rx) = channel();
    let other = std::thread::spawn(move || {
        // B's owner sees the code when A asks
        let code = loop {
            let info = run(&mut b, "peer.info", json!({}));
            if let Some(code) =
                info["pairing"].as_array().and_then(|p| p.iter().find(|x| x["waitingForYou"] == json!(true))).map(|x| x["code"].clone())
            {
                break code;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        tx.send(code).unwrap();
        let r = run(&mut b, "peer.confirmPair", json!({"accept": true}));
        assert_eq!(r["paired"], json!(true), "{r}");
        b
    });
    let asked = run(&mut a, "peer.pair", json!({"address": format!("127.0.0.1:{port}")}));
    assert_eq!(asked["code"], rx.recv().unwrap(), "both screens show the same code");
    let r = run(&mut a, "peer.confirmPair", json!({"accept": true}));
    assert_eq!(r["paired"], json!(true), "{r}");
    let b = other.join().unwrap();
    (a, b)
}

#[test]
fn two_computers_pair_sync_and_bring_files_over() {
    let root = scratch("lan");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    jpeg(&src.join("a.jpg"), 40);
    jpeg(&src.join("b.jpg"), 200);
    jpeg(&src.join("private.jpg"), 120);
    let mut laptop = computer(&root, "Laptop");
    let paths: Vec<String> = ["a.jpg", "b.jpg", "private.jpg"].iter().map(|n| src.join(n).to_string_lossy().into_owned()).collect();
    run(&mut laptop, "library.import", json!({"paths": paths}));
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).map(|p| p.id).unwrap();
    let ids: Vec<PhotoId> = ["a.jpg", "b.jpg"].iter().map(|n| by_name(&laptop, n)).collect();
    let private = by_name(&laptop, "private.jpg");
    // two of them in an album shared with the other computers; the third stays here
    share(&mut laptop, "Trip", &ids);
    let desk = computer(&root, "Desk");
    let (mut laptop, mut desk) = pair(laptop, desk);
    assert_eq!(run(&mut laptop, "peer.info", json!({}))["paired"][0]["name"], json!("Desk"));
    assert_eq!(run(&mut desk, "peer.info", json!({}))["paired"][0]["name"], json!("Laptop"));
    // a first sync, the catalog only: the desk now has the laptop's shared photos and their edits
    run(&mut desk, "peer.set", json!({"device": "Laptop", "content": "catalogOnly"}));
    run(&mut laptop, "photo.rate", json!({"rating": 4, "ids": [ids[0].0]}));
    run(&mut laptop, "photo.rate", json!({"rating": 2, "ids": [private.0]}));
    // the desk listens, the laptop syncs (the desk's address was learned when pairing)
    let (mut laptop, mut desk, r) = {
        let desk_port = run(&mut desk, "peer.visible", json!({"on": true}))["port"].as_u64().unwrap();
        let other = std::thread::spawn(move || {
            run(&mut desk, "peer.listen", json!({"seconds": 60, "syncs": 1}));
            desk
        });
        let r = run(&mut laptop, "peer.sync", json!({"device": "Desk", "address": format!("127.0.0.1:{desk_port}")}));
        (laptop, other.join().unwrap(), r)
    };
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(desk.catalog.len(), 2, "the shared photos, not the third: {r}");
    assert!(desk.catalog.photos().any(|p| p.rating == 4));
    assert!(desk.catalog.albums().any(|a| a.name == "Trip"), "in their album");
    // the laptop's files move (as on another computer, the desk can't reach them now)
    let moved = root.join("moved");
    std::fs::rename(&src, &moved).unwrap();
    for (id, name) in ids.iter().zip(["a.jpg", "b.jpg"]) {
        run(&mut laptop, "photo.relink", json!({"id": id.0, "path": moved.join(name).to_string_lossy()}));
    }
    // the desk takes originals from the laptop now: the second sync brings the files
    run(&mut desk, "peer.set", json!({"device": "Laptop", "content": "originals"}));
    let desk_port = run(&mut desk, "peer.visible", json!({"on": true}))["port"].as_u64().unwrap();
    let _ = desk_port;
    let failed = run(&mut desk, "peer.sync", json!({"device": "Laptop", "address": "127.0.0.1:1"}));
    assert_eq!(failed["ok"], json!(false), "nobody at that address: said so, {failed}");
    let laptop_port = run(&mut laptop, "peer.visible", json!({"on": true}))["port"].as_u64().unwrap();
    let serving = std::thread::spawn(move || {
        run(&mut laptop, "peer.listen", json!({"seconds": 60, "syncs": 1}));
        laptop
    });
    let r = run(&mut desk, "peer.sync", json!({"device": "Laptop", "address": format!("127.0.0.1:{laptop_port}")}));
    let mut laptop = serving.join().unwrap();
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["report"]["files"], json!(2), "{r}");
    for p in desk.catalog.photos() {
        let lightcraft_catalog::Source::File { path } = &p.source else { panic!("a file photo") };
        let path = Path::new(path);
        assert!(path.starts_with(root.join("Desk")), "in the desk's library: {}", path.display());
        assert_eq!(std::fs::read(path).unwrap(), std::fs::read(moved.join(&p.file_name)).unwrap(), "the same bytes");
    }
    // forgotten: the laptop refuses the desk
    run(&mut laptop, "peer.forget", json!({"device": "Desk"}));
    let laptop_port = run(&mut laptop, "peer.visible", json!({"on": true}))["port"].as_u64().unwrap();
    let serving = std::thread::spawn(move || {
        run(&mut laptop, "peer.listen", json!({"seconds": 3}));
        laptop
    });
    let r = run(&mut desk, "peer.sync", json!({"device": "Laptop", "address": format!("127.0.0.1:{laptop_port}")}));
    let _ = serving.join().unwrap();
    assert_eq!(r["ok"], json!(false), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A computer whose sync clock the test moves.
fn clocked(root: &Path, name: &str, clock: &Arc<std::sync::atomic::AtomicU64>) -> Session {
    let mut s = computer(root, name);
    let c = clock.clone();
    s.sync_clock = Box::new(move || c.load(std::sync::atomic::Ordering::Relaxed));
    s
}

#[test]
fn smart_previews_follow_and_automatic_sync_needs_no_gesture() {
    use std::sync::atomic::Ordering;
    let root = scratch("previews");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    jpeg(&src.join("c.jpg"), 90);
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000_000_000));
    let mut laptop = clocked(&root, "Laptop", &clock);
    run(&mut laptop, "library.import", json!({"paths": [src.join("c.jpg").to_string_lossy()]}));
    let id = laptop.catalog.photos().next().unwrap().id;
    run(&mut laptop, "library.smartPreviews", json!({"ids": [id.0]}));
    share(&mut laptop, "Trip", &[id]);
    let desk = clocked(&root, "Desk", &clock);
    let (mut laptop, mut desk) = pair(laptop, desk);
    // the desk syncs automatically with the laptop: it keeps listening for it
    run(&mut desk, "peer.set", json!({"device": "Laptop", "auto": true}));
    desk.poll_peers();
    let desk_port = desk.peer_port().expect("listening for its automatic sync");
    // a first sync by hand brings the photo (its file is still where both can see it)
    let other = std::thread::spawn(move || {
        run(&mut desk, "peer.listen", json!({"seconds": 60, "syncs": 1}));
        desk
    });
    let r = run(&mut laptop, "peer.sync", json!({"device": "Desk", "address": format!("127.0.0.1:{desk_port}")}));
    let mut desk = other.join().unwrap();
    assert_eq!(r["ok"], json!(true), "{r}");
    // the laptop's file moves out of the desk's reach, as on another computer
    let moved = root.join("moved");
    std::fs::rename(&src, &moved).unwrap();
    run(&mut laptop, "photo.relink", json!({"id": id.0, "path": moved.join("c.jpg").to_string_lossy()}));
    // the next sync: the desk (smart previews, the default) gets the photo's preview, not its file
    let other = std::thread::spawn(move || {
        run(&mut desk, "peer.listen", json!({"seconds": 60, "syncs": 1}));
        desk
    });
    let r = run(&mut laptop, "peer.sync", json!({"device": "Desk", "address": format!("127.0.0.1:{desk_port}")}));
    let mut desk = other.join().unwrap();
    assert_eq!(r["ok"], json!(true), "{r}");
    let theirs = desk.catalog.photos().next().unwrap().id;
    // (the desk asked for the preview when the laptop synced: the laptop served it)
    let status = run(&mut desk, "photo.smartPreview", json!({"id": theirs.0}));
    assert_eq!(status["smartPreview"], json!(true), "{status} {r}");
    assert_eq!(status["originalOnline"], json!(false), "the file stays on the laptop");
    // automatic: the laptop rates the photo; once edits have settled, it syncs with no gesture
    run(&mut laptop, "peer.set", json!({"device": "Desk", "auto": true}));
    run(&mut laptop, "photo.rate", json!({"rating": 5, "ids": [id.0]}));
    let other = std::thread::spawn(move || {
        run(&mut desk, "peer.listen", json!({"seconds": 60, "syncs": 1}));
        desk
    });
    let before = run(&mut laptop, "peer.info", json!({}))["reports"].as_array().map_or(0, Vec::len);
    clock.fetch_add(120_000, Ordering::Relaxed);
    let start = std::time::Instant::now();
    while run(&mut laptop, "peer.info", json!({}))["reports"].as_array().map_or(0, Vec::len) == before && start.elapsed().as_secs() < 60 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let desk = other.join().unwrap();
    assert_eq!(desk.catalog.photo(theirs).unwrap().rating, 5, "the rating came on its own");
    let _ = std::fs::remove_dir_all(&root);
}

/// A computer synced automatically is listened for from launch, before anything asks for network sync, and on
/// the port the other computer last reached it at.
#[test]
fn automatic_sync_listens_from_launch_on_the_same_port() {
    let root = scratch("relaunch");
    let (_laptop, mut desk) = pair(computer(&root, "Laptop"), computer(&root, "Desk"));
    run(&mut desk, "peer.set", json!({"device": "Laptop", "auto": true}));
    desk.poll_peers();
    let port = desk.peer_port().expect("listening for its automatic sync");
    drop(desk);
    // (the port is free once the listening thread has seen it should stop)
    let free = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
    });
    assert!(free, "port {port} freed");
    // launch again: no peer.* command, only the frame loop's poll
    let mut desk = Session::new().with_fs();
    desk.peers.configure(Arc::new(MemKeyStore::default()), root.join("Desk-peers.json"), "127.0.0.1:0");
    desk.open_library(root.join("Desk"), false).unwrap();
    assert_eq!(desk.peer_port(), None);
    desk.poll_peers();
    assert_eq!(desk.peer_port(), Some(port), "listening at once, where the laptop last reached it");
    let _ = std::fs::remove_dir_all(&root);
}
