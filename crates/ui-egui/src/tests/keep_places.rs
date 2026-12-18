//! The unnamed faces on screen keep their places when their list is sorted again. Driven through the control channel
//! on the real engine. Recognition is off here, so the engine lists the faces in photo order: the tests put another
//! order on the screen first, as a finished run of the background order would.

use std::sync::Arc;
use std::time::Duration;

use lightcraft_catalog::{Op, PhotoId};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
    h.settle(T);
    r["result"].clone()
}

/// The unnamed tiles on screen as `(photo, region)`, top to bottom, left to right, and the top of the first one.
fn tiles(h: &mut Headless) -> (Vec<(u64, usize)>, i64) {
    let r = h.request("ui.widgets", json!({"filter": "unnamed-face:"}), T);
    let mut out: Vec<(u64, usize, i64, i64)> = r["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let id = w["id"].as_str()?.strip_prefix("unnamed-face:")?;
            let (photo, index) = id.split_once(':')?;
            Some((photo.parse().ok()?, index.parse().ok()?, w["rect"][1].as_f64()? as i64, w["rect"][0].as_f64()? as i64))
        })
        .collect();
    out.sort_by_key(|(_, _, y, x)| (*y, *x));
    (out.iter().map(|t| (t.0, t.1)).collect(), out.first().map_or(0, |t| t.2))
}

/// The People view of the demo library with four unnamed faces in each of six photos, shown in the reverse of the
/// engine's order.
fn reversed() -> Headless {
    let services = Services { png: None, write_shared: Some(Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1000.0, 420.0], 1.0);
    h.settle(T);
    let ids: Vec<PhotoId> = h.app.session.catalog.photos().map(|p| p.id).take(6).collect();
    for id in ids {
        let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = (0..4)
            .map(|i| lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.1 + 0.2 * f64::from(i), y0: 0.2, x1: 0.25 + 0.2 * f64::from(i), y1: 0.6 },
                kind: lightcraft_meta::RegionKind::Face,
                name: None,
                description: None,
            })
            .collect();
        h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    run(&mut h, "view.people", json!({}));
    let (asked, list) = h.app.caches.unnamed.clone().expect("the list was asked for");
    let mut list = (*list).clone();
    assert_eq!(list.faces.len(), 24);
    list.faces.reverse();
    h.app.caches.unnamed = Some((asked, Arc::new(list)));
    h.step();
    h.step();
    h
}

#[test]
fn a_named_face_leaves_and_the_others_stay_where_they_are_and_undo_puts_it_back() {
    let mut h = reversed();
    let (before, _) = tiles(&mut h);
    assert!(before.len() >= 6, "several tiles are on screen: {before:?}");
    assert!(before[0] > before[1], "in the order put there, not the engine's: {before:?}");
    let named = before[1];
    run(&mut h, "faces.nameFaces", json!({"faces": [{"photo": named.0, "index": named.1}], "name": "Ann Lee"}));
    let (after, _) = tiles(&mut h);
    let mut expected = before.clone();
    expected.remove(1);
    assert_eq!(after.get(..expected.len()), Some(&expected[..]), "the next face took its place and nothing else moved");
    run(&mut h, "edit.undo", json!({}));
    let (undone, _) = tiles(&mut h);
    assert_eq!(undone.get(..before.len()), Some(&before[..]), "the face is back where it was");
}

#[test]
fn a_new_row_of_person_cards_does_not_move_the_faces_on_the_screen() {
    let mut h = reversed();
    let (before, top) = tiles(&mut h);
    let named = before[0];
    // the first person: a row of cards appears above the faces
    run(&mut h, "faces.nameFaces", json!({"faces": [{"photo": named.0, "index": named.1}], "name": "Ann Lee"}));
    let (after, top_after) = tiles(&mut h);
    assert_eq!(after.first(), before.get(1), "the next face took its place");
    // (to the pixel: the tops are whole pixels of positions that are not, and a row of cards is a hundred or more)
    assert!((top_after - top).abs() <= 1, "at the same height on the screen: {top}, then {top_after}");
}
