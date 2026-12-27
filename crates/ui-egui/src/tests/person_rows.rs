//! A person's page shows their confirmed faces in at most three rows and the rest behind "Show all N". Driven through
//! the control channel on the real engine (recognition is off here, so the faces are in the order the catalog lists
//! them; picking the varied ones is tested in the engine).

use std::sync::Arc;
use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn region(x: f64, name: Option<&str>) -> lightcraft_meta::Region {
    lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: x, y0: 0.2, x1: x + 0.2, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: name.map(str::to_string),
        description: None,
    }
}

fn set_regions(h: &mut Headless, id: PhotoId, regions: Vec<lightcraft_meta::Region>) {
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = regions;
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
    h.settle(T);
    r["result"].clone()
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

/// The confirmed tiles on screen as `(photo, region, top, left)`, top to bottom, left to right.
fn tiles(h: &mut Headless) -> Vec<(u64, usize, i64, i64)> {
    let r = h.request("ui.widgets", json!({"filter": "person-face:"}), T);
    let mut out: Vec<(u64, usize, i64, i64)> = r["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let id = w["id"].as_str()?.strip_prefix("person-face:")?;
            let (photo, index) = id.split_once(':')?;
            Some((photo.parse().ok()?, index.parse().ok()?, w["rect"][1].as_f64()? as i64, w["rect"][0].as_f64()? as i64))
        })
        .collect();
    out.sort_by_key(|(_, _, y, x)| (*y, *x));
    out
}

fn rows_on_screen(h: &mut Headless) -> usize {
    let mut tops: Vec<i64> = tiles(h).iter().map(|t| t.2).collect();
    tops.dedup();
    tops.len()
}

/// How many tiles a row has, from the first tile's row.
fn per_row(h: &mut Headless) -> usize {
    let t = tiles(h);
    t.iter().take_while(|x| x.2 == t[0].2).count()
}

fn has_button(h: &mut Headless) -> bool {
    h.request("ui.widgets", json!({"filter": "person:showAll"}), T)["result"].as_array().is_some_and(|a| !a.is_empty())
}

/// Ann Lee's page, with `n` confirmed faces in the first photo of the demo library (and nothing else of hers).
fn ann_with(n: usize) -> (Headless, Vec<PhotoId>) {
    let services = Services { png: None, write_shared: Some(Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1400.0, 1100.0], 1.0);
    h.settle(T);
    let ids: Vec<PhotoId> = h.app.session.catalog.photos().map(|p| p.id).take(4).collect();
    set_regions(&mut h, ids[0], (0..n).map(|i| region((i % 60) as f64 * 0.01, Some("Ann Lee"))).collect());
    run(&mut h, "view.person", json!({"name": "Ann Lee"}));
    (h, ids)
}

#[test]
fn many_confirmed_faces_show_three_rows_and_a_button_that_opens_the_rest_in_place() {
    let (mut h, ids) = ann_with(60);
    let per = per_row(&mut h);
    assert!(per >= 3, "a row has several tiles: {per}");
    assert_eq!(rows_on_screen(&mut h), 3, "three rows");
    assert_eq!(tiles(&mut h).len(), 3 * per, "and no more tiles than three rows hold");
    assert!(has_button(&mut h));
    click(&mut h, "person:showAll");
    assert!(rows_on_screen(&mut h) > 3, "the rest opened in place");
    let first: Vec<(u64, usize)> = tiles(&mut h).iter().take(3 * per).map(|t| (t.0, t.1)).collect();
    assert_eq!(first, (0..3 * per).map(|i| (ids[0].0, i)).collect::<Vec<_>>(), "the faces at the top stay where they were");
    click(&mut h, "person:showAll");
    assert_eq!(rows_on_screen(&mut h), 3, "and back to three rows");
}

/// The engine lists 5,000 confirmed faces unless it is asked for more: the page has them all, also the one just confirmed
/// in a photo the catalog lists after those.
#[test]
fn faces_past_the_first_five_thousand_are_on_the_page() {
    let (mut h, ids) = ann_with(5000);
    set_regions(&mut h, ids[1], vec![region(0.3, None)]);
    h.settle(T);
    run(&mut h, "faces.nameFaces", json!({"faces": [{"photo": ids[1].0, "index": 0}], "name": "Ann Lee"}));
    let first = tiles(&mut h)[0];
    assert_eq!((first.0, first.1), (ids[1].0, 0), "the face just confirmed is first");
    let page = h.app.caches.person_page.as_ref().unwrap().4.clone();
    assert_eq!((page.total, page.confirmed.len()), (5001, 5001), "and Show all has every face the header counts");
}

#[test]
fn faces_that_fit_in_three_rows_have_no_button() {
    let (mut h, _) = ann_with(5);
    assert_eq!(tiles(&mut h).len(), 5);
    assert!(!has_button(&mut h));
}

#[test]
fn opening_the_page_again_starts_with_three_rows() {
    let (mut h, _) = ann_with(60);
    click(&mut h, "person:showAll");
    assert!(rows_on_screen(&mut h) > 3);
    run(&mut h, "view.people", json!({}));
    for _ in 0..3 {
        h.step();
    }
    run(&mut h, "view.person", json!({"name": "Ann Lee"}));
    assert_eq!(rows_on_screen(&mut h), 3, "closed again");
}

#[test]
fn a_face_confirmed_during_the_visit_takes_a_place_in_the_three_rows_before_the_others() {
    let (mut h, ids) = ann_with(60);
    set_regions(&mut h, ids[1], vec![region(0.3, None)]);
    set_regions(&mut h, ids[2], vec![region(0.3, None)]);
    h.settle(T);
    let per = per_row(&mut h);
    let before = tiles(&mut h);
    let name = |h: &mut Headless, photo: PhotoId| run(h, "faces.nameFaces", json!({"faces": [{"photo": photo.0, "index": 0}], "name": "Ann Lee"}));
    name(&mut h, ids[1]);
    let after = tiles(&mut h);
    assert_eq!(rows_on_screen(&mut h), 3, "the section does not grow");
    assert_eq!(after.len(), before.len());
    assert_eq!((after[0].0, after[0].1), (ids[1].0, 0), "the new face is first: {after:?}");
    assert_eq!((after[1].0, after[1].1), (ids[0].0, 0), "and the others follow in the order they had");
    name(&mut h, ids[2]);
    let after = tiles(&mut h);
    assert_eq!(
        (after[0].0, after[1].0, after[2].0, after.len()),
        (ids[2].0, ids[1].0, ids[0].0, 3 * per),
        "the latest first, then the one before: {after:?}"
    );
    // opened, the same faces stay at the top and the rest follow
    click(&mut h, "person:showAll");
    let open = tiles(&mut h);
    assert_eq!(open.iter().take(3 * per).map(|t| (t.0, t.1)).collect::<Vec<_>>(), after.iter().map(|t| (t.0, t.1)).collect::<Vec<_>>());
    assert_eq!((open[3 * per].0, open[3 * per].1), (ids[0].0, 3 * per - 2), "the rest as before: {:?}", &open[3 * per..]);
}
