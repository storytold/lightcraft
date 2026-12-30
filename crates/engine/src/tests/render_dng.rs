//! Render to DNG on the selected photos (`photo.renderDng`, #4893): the edit baked into a linear
//! DNG next to the original, added to the library and stacked on top of it.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::cmd::render_dng;

/// A test's folder, removed when the test ends, also when an assertion fails.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("lc-render-dng-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

fn png(path: &Path, seed: u8) {
    let img = lightcraft_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 6) as u8, (y * 9) as u8, seed, 255]);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The mean of a DNG's developed pixels.
fn brightness(path: &str) -> f32 {
    let raw = lightcraft_raw::decode(&std::fs::read(path).unwrap()).unwrap();
    let dev = raw.develop(lightcraft_raw::Method::Ahd).unwrap();
    dev.data.iter().map(|p| p.iter().sum::<f32>()).sum::<f32>() / dev.data.len().max(1) as f32
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn library_with(dir: &Path, names: &[&str]) -> (Session, Vec<PhotoId>) {
    let paths: Vec<String> = names
        .iter()
        .zip(3u8..)
        .map(|(n, seed)| {
            let p = dir.join(n);
            png(&p, seed);
            p.to_string_lossy().into_owned()
        })
        .collect();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({ "paths": paths })).unwrap();
    let ids = r["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).map(PhotoId).collect();
    (s, ids)
}

/// Each selected photo gets a DNG of its edit next to it, added to the library on top of an
/// expanded stack with its original, and the DNGs end up selected.
#[test]
fn each_photo_gets_a_dng_of_its_edit_stacked_on_its_original() {
    let dir = temp_dir("stack");
    let (mut s, originals) = library_with(&dir.0, &["a.png", "b.png"]);
    s.execute("library.select", &json!({"ids": [originals[0].0, originals[1].0]})).unwrap();
    let r = s.execute("photo.renderDng", &json!({})).unwrap();
    let rendered = r["rendered"].as_array().unwrap();
    assert_eq!((rendered.len(), r["failed"].as_array().unwrap().len()), (2, 0), "{r}");
    for (v, orig) in rendered.iter().zip(&originals) {
        let path = v["path"].as_str().unwrap();
        assert!(path.ends_with(&format!("{}.dng", render_dng::SUFFIX)), "{path}");
        assert_eq!(Path::new(path).parent(), Some(dir.0.as_path()), "next to the original");
        let new = PhotoId(v["id"].as_u64().unwrap());
        assert_eq!(v["original"].as_u64(), Some(orig.0));
        let st = s.catalog.stack_of(new).expect("stacked");
        assert_eq!((st.top(), st.photos.contains(orig), st.collapsed), (new, true, false), "on top of its original, expanded");
        assert!(s.selection.contains(new), "the DNGs are selected");
    }
}

/// The edit is baked in: a brighter edit renders a brighter DNG. A second render never replaces
/// the first file, and the same edit rendered again isn't added twice (nor left on disk).
#[test]
fn the_edit_is_baked_in_and_a_render_never_replaces_a_file() {
    let dir = temp_dir("edit");
    let (mut s, originals) = library_with(&dir.0, &["beach.png"]);
    let id = originals[0].0;
    // the photos named are rendered whatever is selected, also when nothing is
    s.selection = crate::Selection::default();
    let first = s.execute("photo.renderDng", &json!({"ids": [id]})).unwrap();
    let first_path = first["rendered"][0]["path"].as_str().unwrap_or_else(|| panic!("{first}")).to_string();
    let first_bytes = std::fs::read(&first_path).unwrap();
    let again = s.execute("photo.renderDng", &json!({"ids": [id]})).unwrap();
    assert_eq!(again["rendered"][0]["reused"], true, "{again}");
    assert_eq!(again["rendered"][0]["id"], first["rendered"][0]["id"], "{again}");
    assert_eq!(files(&dir.0), ["beach-Rendered.dng", "beach.png"], "no second copy of the same render");
    s.execute("develop.set", &json!({"ids": [id], "control": "light.exposure", "value": 1.0})).unwrap();
    let brighter = s.execute("photo.renderDng", &json!({"ids": [id]})).unwrap();
    let brighter_path = brighter["rendered"][0]["path"].as_str().unwrap().to_string();
    assert_ne!(brighter_path, first_path, "{brighter}");
    assert_eq!(std::fs::read(&first_path).unwrap(), first_bytes, "the first DNG is untouched");
    assert!(brightness(&brighter_path) > 1.3 * brightness(&first_path), "+1 EV is baked into the DNG");
}

/// A photo with no folder of its own (a demo photo) is reported, not skipped silently, and nothing
/// is written for it.
#[test]
fn a_photo_without_a_folder_is_reported() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let r = s.execute("photo.renderDng", &json!({"ids": [id.0]})).unwrap();
    assert!(r["rendered"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["failed"][0]["photo"].as_u64(), Some(id.0), "{r}");
    assert!(r["failed"][0]["error"].as_str().unwrap().contains("folder"), "{r}");
}

/// Stopped before it starts, a render writes nothing and adds nothing.
#[test]
fn a_cancelled_render_writes_and_adds_nothing() {
    let dir = temp_dir("cancel");
    let (mut s, originals) = library_with(&dir.0, &["a.png", "b.png"]);
    let photos = s.catalog.photos().count();
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0, originals[1].0]})).unwrap();
    let mut written = Vec::new();
    let mut write = |path: &str, _: &[u8], _: &render_dng::HeldPaths| {
        written.push(path.to_string());
        Ok(path.to_string())
    };
    let rendered = plan.render(&mut write, &AtomicBool::new(true), &mut |_, _| {});
    assert!(rendered.cancelled && written.is_empty(), "{written:?}");
    let r = render_dng::apply(&mut s, rendered).unwrap();
    assert_eq!((r["rendered"].as_array().unwrap().len(), r["cancelled"].as_bool()), (0, Some(true)), "{r}");
    assert_eq!(s.catalog.photos().count(), photos);
}

/// A DNG that is already in the library by its own path when the render is added (an auto-import
/// took it while it rendered) is that render: it is kept on disk and stacked, not removed as a
/// duplicate (CodeRabbit on #4896).
#[test]
fn a_dng_imported_while_it_rendered_is_kept_and_stacked() {
    let dir = temp_dir("imported");
    let (mut s, originals) = library_with(&dir.0, &["dune.png"]);
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0]})).unwrap();
    let rendered = plan.render(&mut render_dng::write_new, &AtomicBool::new(false), &mut |_, _| {});
    let path = dir.0.join("dune-Rendered.dng").to_string_lossy().into_owned();
    let early = s.execute("library.import", &json!({"paths": [path]})).unwrap();
    let early = early["imported"][0].as_u64().unwrap();
    let r = render_dng::apply(&mut s, rendered).unwrap();
    assert_eq!((r["rendered"][0]["id"].as_u64(), r["rendered"][0]["reused"].as_bool()), (Some(early), Some(false)), "{r}");
    assert!(Path::new(&path).exists(), "the library photo keeps its file");
    let st = s.catalog.stack_of(PhotoId(early)).expect("stacked");
    assert_eq!((st.top(), st.photos.contains(&originals[0])), (PhotoId(early), true));
}

/// A targeted photo that isn't in the library is reported in `failed`, not dropped: also when it is
/// the only one, which would otherwise answer with nothing rendered and nothing failed (eliets2 on
/// #4896).
#[test]
fn a_photo_not_in_the_library_is_reported() {
    let dir = temp_dir("missing");
    let (mut s, originals) = library_with(&dir.0, &["reef.png"]);
    let gone = 999_999;
    let r = s.execute("photo.renderDng", &json!({"ids": [originals[0].0, gone]})).unwrap();
    assert_eq!(r["rendered"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["failed"][0]["photo"].as_u64(), Some(gone), "{r}");
    let only = s.execute("photo.renderDng", &json!({"ids": [gone]})).unwrap();
    assert_eq!(only["failed"][0]["photo"].as_u64(), Some(gone), "{only}");
    assert!(only["failed"][0]["error"].as_str().unwrap().contains("not in the library"), "{only}");
}

/// The same edit rendered again reuses the photo already in the library; one that was unstacked
/// since is stacked on its original again (eliets2 on #4896).
#[test]
fn a_reused_render_that_was_unstacked_is_stacked_again() {
    let dir = temp_dir("restack");
    let (mut s, originals) = library_with(&dir.0, &["cove.png"]);
    let first = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    let dng = PhotoId(first["rendered"][0]["id"].as_u64().unwrap_or_else(|| panic!("{first}")));
    s.execute("stack.ungroup", &json!({"ids": [dng.0]})).unwrap();
    assert!(s.catalog.stack_of(dng).is_none(), "precondition: unstacked");
    let again = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    assert_eq!((again["rendered"][0]["id"].as_u64(), again["rendered"][0]["reused"].as_bool()), (Some(dng.0), Some(true)), "{again}");
    let st = s.catalog.stack_of(dng).expect("stacked again");
    assert_eq!((st.top(), st.photos.contains(&originals[0])), (dng, true));
}

/// Selecting the render drops the spot and mask chosen on the original: `spot.delete` without an index must not take a
/// spot of the DNG nobody selected there.
#[test]
fn a_reused_render_does_not_keep_the_originals_selected_spot() {
    let dir = temp_dir("spot");
    let (mut s, originals) = library_with(&dir.0, &["a.png"]);
    let spot = json!({"mode": "heal", "points": [[0.5, 0.5]], "source": [0.2, 0.0]});
    s.execute("library.select", &json!({"ids": [originals[0].0]})).unwrap();
    s.execute("spot.add", &spot).unwrap();
    let dng = PhotoId(s.execute("photo.renderDng", &json!({})).unwrap()["rendered"][0]["id"].as_u64().unwrap());
    // (the DNG gets a spot of its own, at the index the original's has)
    s.execute("library.select", &json!({"ids": [dng.0]})).unwrap();
    s.execute("spot.add", &spot).unwrap();
    s.execute("library.select", &json!({"ids": [originals[0].0]})).unwrap();
    s.execute("spot.select", &json!({"index": 0})).unwrap();
    s.active_mask = Some(0);

    let again = s.execute("photo.renderDng", &json!({})).unwrap();
    assert_eq!((again["rendered"][0]["id"].as_u64(), again["rendered"][0]["reused"].as_bool()), (Some(dng.0), Some(true)), "{again}");
    assert_eq!((s.selection.active, s.active_spot, s.active_mask), (Some(dng), None, None));
    assert!(s.execute("spot.delete", &json!({})).is_err(), "no spot is selected on the DNG");
    assert_eq!(s.develop_of(dng).unwrap().spots.len(), 1);
}

/// A reused render that someone put in another stack is left there, and the result says it isn't
/// on its original.
#[test]
fn a_reused_render_in_another_stack_is_left_there_and_said() {
    let dir = temp_dir("other-stack");
    let (mut s, originals) = library_with(&dir.0, &["kelp.png", "tide.png"]);
    let first = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    let dng = PhotoId(first["rendered"][0]["id"].as_u64().unwrap_or_else(|| panic!("{first}")));
    s.execute("stack.ungroup", &json!({"ids": [dng.0]})).unwrap();
    s.execute("stack.group", &json!({"ids": [originals[1].0, dng.0], "top": originals[1].0})).unwrap();
    let again = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    assert_eq!(again["rendered"][0]["reused"], true, "{again}");
    assert!(again["rendered"][0]["warning"].as_str().is_some_and(|w| w.contains("another stack")), "{again}");
    let st = s.catalog.stack_of(dng).expect("still stacked");
    assert_eq!((st.photos.contains(&originals[1]), st.photos.contains(&originals[0])), (true, false), "left where it was put");
}

/// A DNG whose original was removed from the library while it rendered is added, and the result
/// says it couldn't be stacked instead of reporting it as stacked (eliets2 on #4896).
#[test]
fn a_dng_whose_original_went_while_it_rendered_says_it_is_not_stacked() {
    let dir = temp_dir("orphan");
    let (mut s, originals) = library_with(&dir.0, &["shoal.png"]);
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0]})).unwrap();
    let rendered = plan.render(&mut render_dng::write_new, &AtomicBool::new(false), &mut |_, _| {});
    s.execute("photo.deletePermanently", &json!({"ids": [originals[0].0]})).unwrap();
    let r = render_dng::apply(&mut s, rendered).unwrap();
    let new = PhotoId(r["rendered"][0]["id"].as_u64().unwrap_or_else(|| panic!("{r}")));
    assert!(s.catalog.stack_of(new).is_none());
    assert!(r["rendered"][0]["warning"].as_str().is_some_and(|w| w.contains("not stacked")), "{r}");
}

/// Given a first render whose file was replaced by another since, rendering the same edit again keeps the new DNG and
/// says where it is. The library still knows the old bytes, so the import takes the new DNG for a duplicate, and
/// removing it would leave no copy of the render (wanikhawar on #4896).
#[test]
fn a_render_is_kept_when_the_librarys_copy_was_replaced() {
    let dir = temp_dir("replaced");
    let (mut s, originals) = library_with(&dir.0, &["mesa.png"]);
    let first = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    let first_path = first["rendered"][0]["path"].as_str().unwrap_or_else(|| panic!("{first}")).to_string();
    let render = std::fs::read(&first_path).unwrap();
    // the same length, so only the bytes tell them apart
    let other: Vec<u8> = render.iter().map(|b| !b).collect();
    std::fs::write(&first_path, &other).unwrap();
    let again = s.execute("photo.renderDng", &json!({"ids": [originals[0].0]})).unwrap();
    assert!(again["rendered"].as_array().unwrap().is_empty(), "the replaced file isn't given as the render: {again}");
    let kept = again["failed"][0]["file"].as_str().unwrap_or_else(|| panic!("{again}"));
    assert!(again["failed"][0]["error"].as_str().unwrap().contains(kept), "{again}");
    assert!(std::fs::read(kept).unwrap() == render, "the new DNG is on disk where the result says");
    assert!(std::fs::read(&first_path).unwrap() == other, "the other file is untouched");
}

/// A file that takes the picked name before the DNG is written (as a second render running at the same time would) keeps
/// its bytes: the DNG gets the next free name, and is added from there (wanikhawar on #4896).
#[test]
fn a_file_that_takes_the_name_first_is_not_replaced() {
    let dir = temp_dir("collision");
    let (mut s, originals) = library_with(&dir.0, &["fjord.png"]);
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0]})).unwrap();
    let mut picked = String::new();
    let mut write = |path: &str, bytes: &[u8], held: &render_dng::HeldPaths| {
        picked = path.to_string();
        std::fs::write(path, b"another job's render").unwrap();
        render_dng::write_new(path, bytes, held)
    };
    let rendered = plan.render(&mut write, &AtomicBool::new(false), &mut |_, _| {});
    let r = render_dng::apply(&mut s, rendered).unwrap();
    assert_eq!(std::fs::read(&picked).unwrap(), b"another job's render");
    let path = r["rendered"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}"));
    assert_ne!(path, picked);
    assert!(brightness(path) > 0.0, "the DNG is whole under its own name");
    assert_eq!(files(&dir.0).len(), 3, "the original, the other file and the DNG: {:?}", files(&dir.0));
}

/// A DNG moved outside the app leaves its record at the old path. A new render doesn't take that name, neither when it
/// is picked nor when the picked one is taken before the write: it would be given as the photo recorded there, with
/// that photo's edits (wanikhawar on #4896).
#[test]
fn a_render_never_takes_the_path_of_a_photo_whose_file_is_away() {
    let dir = temp_dir("held");
    let (mut s, originals) = library_with(&dir.0, &["cove.png"]);
    let id = originals[0].0;
    let render = |s: &mut Session, exposure: f64, race: bool| {
        s.execute("develop.set", &json!({"ids": [id], "control": "light.exposure", "value": exposure})).unwrap();
        let plan = render_dng::plan(s, &json!({"ids": [id]})).unwrap();
        let mut write = |path: &str, bytes: &[u8], held: &render_dng::HeldPaths| {
            if race {
                std::fs::write(path, b"another job's render").unwrap();
            }
            render_dng::write_new(path, bytes, held)
        };
        let rendered = plan.render(&mut write, &AtomicBool::new(false), &mut |_, _| {});
        let r = render_dng::apply(s, rendered).unwrap();
        let v = r["rendered"][0].clone();
        (v["id"].as_u64().unwrap_or_else(|| panic!("{r}")), v["path"].as_str().unwrap().to_string())
    };
    let first = render(&mut s, 0.0, false);
    // it is moved: its name looks free
    std::fs::rename(&first.1, dir.0.join("moved.dng")).unwrap();
    let second = render(&mut s, 0.5, false);
    assert!(second.0 != first.0 && second.1 != first.1, "a photo of its own: {first:?} {second:?}");
    // a free name (3) before one whose file is away too (4): when the free one is taken before the write, the next to
    // try is the one that only looks free
    let between = dir.0.join("cove-Rendered-3.dng");
    std::fs::write(&between, b"in the way").unwrap();
    let third = render(&mut s, 1.0, false);
    std::fs::remove_file(&third.1).unwrap();
    std::fs::remove_file(&between).unwrap();
    let fourth = render(&mut s, 1.5, true);
    assert!(between.exists(), "the free name was picked, and taken first: {:?}", files(&dir.0));
    assert!([&first, &second, &third].iter().all(|x| x.0 != fourth.0 && x.1 != fourth.1), "a photo of its own: {third:?} {fourth:?}");
}

/// A photo whose render can't be set up (AI Defringe is on and its model isn't installed) is reported, and the photos
/// around it still render (wanikhawar on #4896).
#[test]
fn a_photo_that_cant_be_prepared_doesnt_stop_the_others() {
    let dir = temp_dir("prepare");
    let (mut s, originals) = library_with(&dir.0, &["a.png", "b.png", "c.png"]);
    let mut d = (*s.develop_of(originals[1]).unwrap_or_default()).clone();
    d.optics.ai_defringe = 100.0;
    d.optics.ai_defringe_on = Some(true);
    s.set_develop(originals[1], d, "AI Defringe").unwrap();
    let ids: Vec<u64> = originals.iter().map(|id| id.0).collect();
    let r = s.execute("photo.renderDng", &json!({"ids": ids})).unwrap();
    let done: Vec<_> = r["rendered"].as_array().unwrap().iter().map(|v| v["original"].as_u64()).collect();
    assert_eq!(done, [Some(ids[0]), Some(ids[2])], "{r}");
    assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!((r["failed"][0]["photo"].as_u64(), r["failed"][0]["file"].as_str()), (Some(ids[1]), Some("b.png")), "{r}");
    assert!(r["failed"][0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{r}");
}

/// Renders `ids` and gives back the reply's `rendered` rows.
fn rendered(s: &mut Session, ids: &[PhotoId]) -> Vec<serde_json::Value> {
    let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
    let r = s.execute("photo.renderDng", &json!({ "ids": ids })).unwrap();
    assert_eq!(r["failed"], json!([]), "{r}");
    r["rendered"].as_array().unwrap().clone()
}

fn id_of(row: &serde_json::Value) -> PhotoId {
    PhotoId(row["id"].as_u64().unwrap_or_else(|| panic!("{row}")))
}

/// A photo and its virtual copy with the same edit give the same DNG: a row for each, but the DNG is selected once, so
/// the next command on the selection does its work once (wanikhawar on #4896).
#[test]
fn a_photo_and_its_unchanged_copy_select_their_dng_once() {
    let dir = temp_dir("copy");
    let (mut s, originals) = library_with(&dir.0, &["fern.png"]);
    let copy = s.execute("photo.virtualCopy", &json!({"ids": [originals[0].0]})).unwrap();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(originals[0])).unwrap_or_else(|| panic!("{copy}")).id;
    let rows = rendered(&mut s, &[originals[0], copy]);
    assert_eq!(rows.iter().map(|v| v["original"].as_u64()).collect::<Vec<_>>(), [Some(originals[0].0), Some(copy.0)], "a row each");
    assert_eq!(id_of(&rows[0]), id_of(&rows[1]), "of one DNG");
    assert_eq!(s.selection.ids, [id_of(&rows[0])]);
    let photos = s.catalog.photos().count();
    s.execute("photo.virtualCopy", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().count(), photos + 1, "one copy of the one DNG");
}

/// The same edit rendered again shows its DNG when the stack was collapsed under another photo since; the rest of the
/// stack keeps its order (wanikhawar on #4896).
#[test]
fn a_reused_render_comes_back_to_the_top_of_its_stack() {
    let dir = temp_dir("promote");
    let (mut s, originals) = library_with(&dir.0, &["moss.png", "reed.png"]);
    let dng = id_of(&rendered(&mut s, &originals[..1])[0]);
    s.execute("stack.group", &json!({"ids": [originals[1].0, originals[0].0, dng.0], "top": originals[1].0, "collapsed": true})).unwrap();
    let before = s.catalog.stack_of(dng).unwrap().clone();
    assert!(before.top() == originals[1] && before.collapsed, "precondition: hidden {before:?}");
    assert_eq!(id_of(&rendered(&mut s, &originals[..1])[0]), dng);
    let st = s.catalog.stack_of(dng).unwrap();
    assert_eq!((st.top(), st.collapsed), (dng, false));
    let others = |st: &lightcraft_catalog::Stack| st.photos.iter().copied().filter(|p| *p != dng).collect::<Vec<_>>();
    assert_eq!(others(st), others(&before));
}

/// A DNG that was imported and put in a stack of its own while the others still rendered stays in that stack: the stack
/// isn't merged into the original's (wanikhawar on #4896).
#[test]
fn a_dng_stacked_elsewhere_while_it_rendered_is_left_there() {
    let dir = temp_dir("path-stack");
    let (mut s, originals) = library_with(&dir.0, &["dune.png", "surf.png"]);
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0]})).unwrap();
    let written = plan.render(&mut render_dng::write_new, &AtomicBool::new(false), &mut |_, _| {});
    let path = dir.0.join("dune-Rendered.dng").to_string_lossy().into_owned();
    let dng = PhotoId(s.execute("library.import", &json!({"paths": [path]})).unwrap()["imported"][0].as_u64().unwrap());
    s.execute("stack.group", &json!({"ids": [originals[1].0, dng.0], "top": originals[1].0})).unwrap();
    let r = render_dng::apply(&mut s, written).unwrap();
    assert!(r["rendered"][0]["warning"].as_str().is_some_and(|w| w.contains("another stack")), "{r}");
    assert_eq!(s.catalog.stack_of(dng).unwrap().photos, [originals[1], dng]);
    assert!(s.catalog.stack_of(originals[0]).is_none());
}

/// An XMP sidecar left behind by a DNG that is gone holds that DNG's edits: a new render doesn't take a name one is
/// waiting at, neither when the name is picked nor when the picked one is taken before the write (wanikhawar on #4896).
#[test]
fn a_render_never_takes_the_name_of_a_left_over_sidecar() {
    let dir = temp_dir("sidecar");
    let (mut s, originals) = library_with(&dir.0, &["glen.png"]);
    let stale = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasSettings="True" crs:Exposure2012="+3.00"/></rdf:RDF></x:xmpmeta>"#;
    // (both ways a sidecar is named; the name between them is free, and is taken before the write)
    for name in ["glen-Rendered.dng.xmp", "glen-Rendered-3.xmp"] {
        std::fs::write(dir.0.join(name), stale).unwrap();
    }
    let plan = render_dng::plan(&mut s, &json!({"ids": [originals[0].0]})).unwrap();
    let mut picked = String::new();
    let mut write = |path: &str, bytes: &[u8], held: &render_dng::HeldPaths| {
        picked = path.to_string();
        std::fs::write(path, b"another job's render").unwrap();
        render_dng::write_new(path, bytes, held)
    };
    let written = plan.render(&mut write, &AtomicBool::new(false), &mut |_, _| {});
    let r = render_dng::apply(&mut s, written).unwrap();
    assert!(picked.ends_with("glen-Rendered-2.dng"), "{picked}");
    assert!(r["rendered"][0]["path"].as_str().is_some_and(|p| p.ends_with("glen-Rendered-4.dng")), "{r}");
    assert_eq!(s.develop_of(id_of(&r["rendered"][0])).unwrap().light.exposure, 0.0, "the edit is in the pixels, and no other is added");
}

/// The same edit rendered again when its DNG is in Recently Deleted brings that photo back, as an import does: with its
/// own file when that is still there (the new one isn't kept twice), else with the new one (wanikhawar on #4896).
#[test]
fn a_render_that_was_deleted_is_brought_back() {
    for file_is_there in [true, false] {
        let dir = temp_dir(&format!("deleted-{file_is_there}"));
        let (mut s, originals) = library_with(&dir.0, &["cape.png"]);
        let first = rendered(&mut s, &originals).remove(0);
        let first_path = first["path"].as_str().unwrap().to_string();
        let bytes = std::fs::read(&first_path).unwrap();
        s.execute("photo.delete", &json!({"ids": [id_of(&first).0]})).unwrap();
        assert!(s.catalog.photo(id_of(&first)).unwrap().deleted, "precondition: in Recently Deleted");
        if !file_is_there {
            std::fs::remove_file(&first_path).unwrap();
        }
        let again = rendered(&mut s, &originals).remove(0);
        assert_eq!((id_of(&again), again["reused"].as_bool()), (id_of(&first), Some(true)), "{again}");
        let path = again["path"].as_str().unwrap();
        assert_eq!(path == first_path, file_is_there, "{again}");
        let photo = s.catalog.photo(id_of(&again)).unwrap();
        assert!(!photo.deleted && matches!(&photo.source, lightcraft_catalog::Source::File { path: at } if at == path), "{:?}", photo.source);
        assert!(std::fs::read(path).unwrap() == bytes, "the photo has its file");
        assert_eq!(files(&dir.0).len(), 2, "the original and one DNG: {:?}", files(&dir.0));
        assert_eq!(s.catalog.stack_of(id_of(&again)).map(|st| st.top()), Some(id_of(&again)), "on top of its original");
    }
}
