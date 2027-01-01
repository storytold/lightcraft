//! Pinned points: places on a photo whose pixel values stay in view under the histogram while the photo is edited
//! (`view.pixelPins`). They belong to the session, not to the edit: nothing is saved, and there is nothing to undo.
//!
//! A point is kept on the photo itself, before its rotation, lens corrections, perspective and crop, so it stays on
//! what it was put on when those change. Outside this file a point is a fraction of the photo as it is shown
//! ([`PinMap`] converts). The colours are read from the scopes' frame, as the readout under the pointer is
//! ([`crate::panels::scopes::color_at`]).

use std::collections::BTreeMap;

use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_develop::DevelopSettings;
use lightcraft_engine::pipeline::OutputSpace;
use lightcraft_geom::{Orientation, Point};
use lightcraft_pipeline::upright::{Solved, needs_resolution};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::panels::detail::CanvasMap;
use crate::state::{RightPanel, ViewMode};

/// The most points on one photo: their rows stand above the Edit panel's sliders and take their room.
pub(crate) const MAX: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pin {
    /// What the point is called, 1 to [`MAX`]: it keeps it when others go.
    pub number: u8,
    /// Its place on the photo as the file holds it, as fractions of its width and height.
    at: [f64; 2],
}

/// The points of each photo, until the app closes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PixelPins {
    /// Two libraries can give the same id to different photos.
    library: u64,
    photos: BTreeMap<PhotoId, Vec<Pin>>,
    /// The last change, for screen readers.
    said: Option<(PhotoId, String)>,
    /// The point the keyboard goes to once it is drawn, with the passes left to try: a menu that closes first gives
    /// the focus back to what opened it.
    pub(crate) focus: Option<(u8, u8)>,
}

impl PixelPins {
    pub(crate) fn of(&self, library: u64, photo: PhotoId) -> &[Pin] {
        self.photos.get(&photo).filter(|_| self.library == library).map_or(&[], Vec::as_slice)
    }

    fn of_mut(&mut self, library: u64, photo: PhotoId) -> &mut Vec<Pin> {
        if self.library != library {
            *self = Self { library, ..Self::default() };
        }
        self.photos.entry(photo).or_default()
    }

    /// What the last change to the points of `photo` was.
    pub(crate) fn said(&self, library: u64, photo: PhotoId) -> Option<&str> {
        self.said.as_ref().filter(|(of, _)| *of == photo && self.library == library).map(|(_, text)| text.as_str())
    }
}

/// The points of `photo`.
pub(crate) fn of(app: &LightcraftApp, photo: PhotoId) -> &[Pin] {
    app.ui.pixel_pins.of(app.session.library_generation(), photo)
}

/// Whether the points are drawn on the photo: while their values are up beside it.
pub(crate) fn on_photo(app: &LightcraftApp) -> bool {
    app.ui.view == ViewMode::Detail && app.ui.right == RightPanel::Edit && app.ui.pixel_values && !app.ui.fullscreen
}

/// Between a place on a photo and the same place on the photo as some settings show it.
struct Layout {
    map: CanvasMap,
    turn: Orientation,
}

impl Layout {
    /// The side of the square the shown photo is laid out in here: any size does, as places are fractions of it.
    const SIDE: f32 = 1000.0;

    /// `solved` is what a render of `photo` worked out; `None` when `develop` needs that and it isn't there or is for
    /// other settings.
    fn new(photo: &Photo, develop: &DevelopSettings, solved: Option<Solved>) -> Option<Self> {
        let (w, h) = (photo.width.max(1) as usize, photo.height.max(1) as usize);
        let mut develop = std::borrow::Cow::Borrowed(develop);
        if needs_resolution(&develop) {
            let solved = solved.filter(|solved| solved.fits(&develop))?;
            develop.to_mut().geometry.upright_transform = Some(solved.transform);
        }
        let frame = lightcraft_pipeline::geometry::Frame::with_lens(w, h, &develop, true, photo.embedded_lens.as_deref());
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(Self::SIDE));
        Some(Self { map: CanvasMap::new(&frame, rect).for_mask(true), turn: develop.orientation })
    }

    /// Where `pin` is on the shown photo, or `None` when it is cropped away.
    fn shown(&self, pin: &Pin) -> Option<[f32; 2]> {
        let (x, y) = self.turn.map(pin.at[0], pin.at[1], 1.0, 1.0);
        let at = self.map.try_screen(Point::new(x, y))? / Self::SIDE;
        // (a point on the very edge comes back a hair past it)
        let inside = |v: f32| (-1e-3..=1.001).contains(&v);
        (inside(at.x) && inside(at.y)).then(|| [at.x.clamp(0.0, 1.0), at.y.clamp(0.0, 1.0)])
    }

    /// The place on the photo that shows at `at`, or `None` where there is no photo: an empty corner that a
    /// perspective correction left.
    fn kept(&self, [x, y]: [f32; 2]) -> Option<[f64; 2]> {
        let on = self.map.norm(egui::pos2(x * Self::SIDE, y * Self::SIDE));
        let inside = |v: f64| (-1e-3..=1.001).contains(&v);
        if !(inside(on.x) && inside(on.y)) {
            return None;
        }
        let (x, y) = self.turn.inverse().map(on.x.clamp(0.0, 1.0), on.y.clamp(0.0, 1.0), 1.0, 1.0);
        Some([x, y])
    }
}

/// Where the places of a photo show.
pub(crate) struct PinMap {
    now: Layout,
    /// In the render the colours are read from, which may be of an earlier state of the edit.
    read: Option<Layout>,
}

impl PinMap {
    /// `None` while an automatic perspective correction that the edit names but doesn't hold is being worked out by the
    /// render the points are read from: nobody knows before where a place on the photo shows.
    pub(crate) fn new(app: &LightcraftApp, photo: PhotoId) -> Option<Self> {
        let photo = app.session.catalog.photo(photo)?;
        let frame = app.renderer.scope_frame.as_ref().filter(|frame| frame.photo == photo.id);
        let now = Layout::new(photo, &photo.develop, frame.and_then(|frame| frame.upright))?;
        Some(Self { now, read: frame.and_then(|frame| Layout::new(photo, &frame.develop, frame.upright)) })
    }

    /// Where `pin` is on the photo as it is shown now, or `None` when it is cropped away.
    pub(crate) fn shown(&self, pin: &Pin) -> Option<[f32; 2]> {
        self.now.shown(pin)
    }
}

/// What a point reads.
pub(crate) enum Reading {
    /// The colour, encoded in the space beside it; of the edit before while its render is on the way.
    Color([u8; 3], OutputSpace),
    /// The first render is on its way.
    Measuring,
    /// The photo couldn't be rendered as it is now: an earlier colour would pass for the current one.
    Unavailable,
}

/// What `pin`, a point that shows, reads.
fn reading(app: &LightcraftApp, photo: PhotoId, map: &PinMap, pin: &Pin) -> Reading {
    if app.renderer.newest_scope_render_failed(photo) {
        return Reading::Unavailable;
    }
    let at = map.read.as_ref().and_then(|read| read.shown(pin));
    at.and_then(|at| crate::panels::scopes::color_at(app, photo, at)).map_or(Reading::Measuring, |(rgb, space)| Reading::Color(rgb, space))
}

/// What `pin` reads, `map` being the photo's [`PinMap`]; `None` when it is cropped away.
pub(crate) fn read(app: &LightcraftApp, photo: PhotoId, map: Option<&PinMap>, pin: &Pin) -> Option<Reading> {
    match map {
        Some(map) => map.shown(pin).map(|_| reading(app, photo, map, pin)),
        None if app.renderer.newest_scope_render_failed(photo) => Some(Reading::Unavailable),
        None => Some(Reading::Measuring),
    }
}

/// The colour space the points of `photo` are read in, when there are any with a colour.
pub(crate) fn space(app: &LightcraftApp, photo: PhotoId) -> Option<OutputSpace> {
    let pins = of(app, photo);
    if pins.is_empty() {
        return None;
    }
    let map = PinMap::new(app, photo)?;
    pins.iter().find_map(|pin| match read(app, photo, Some(&map), pin) {
        Some(Reading::Color(_, space)) => Some(space),
        _ => None,
    })
}

/// The places tried for a point put down without a pointer: this many each way from the middle, a sixteenth of what
/// shows of the photo apart.
const PLACES: i32 = 7;
/// How far apart on screen two rings with their numbers are clear of each other.
const CLEAR: f32 = 30.0;

/// Where a point put down without a pointer goes: the middle of what shows of the edited photo, or the nearest place to
/// it that is clear of the points there already.
pub(crate) fn free_place(app: &LightcraftApp, photo: PhotoId) -> [f32; 2] {
    let shown = app.image_rect.zip(app.canvas_rect).map(|(img, canvas)| {
        let pane = app.after_pane.unwrap_or(canvas);
        (img, crate::panels::scopes::edited_area(img, canvas, pane, app.ui.before_after))
    });
    let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(Layout::SIDE));
    let (img, area) = shown.filter(|(_, area)| area.is_positive()).unwrap_or((whole, whole));
    let place = |at: egui::Pos2| -> [f32; 2] { ((at - img.min) / img.size()).into() };
    let middle = place(area.center());
    let Some(map) = PinMap::new(app, photo) else { return middle };
    let taken: Vec<_> = of(app, photo).iter().filter_map(|pin| map.shown(pin)).map(|at| img.min + img.size() * egui::Vec2::from(at)).collect();
    let steps = || -PLACES..=PLACES;
    let mut offsets: Vec<_> = steps().flat_map(|x| steps().map(move |y| area.size() * egui::vec2(x as f32, y as f32) / 16.0)).collect();
    offsets.sort_by(|a, b| a.length_sq().total_cmp(&b.length_sq()));
    let apart = CLEAR.max(area.size().min_elem() / 8.0);
    let mut best: Option<(f32, [f32; 2])> = None;
    for at in offsets.into_iter().map(|by| area.center() + by) {
        let room = taken.iter().map(|t| t.distance(at)).fold(f32::INFINITY, f32::min);
        // (an empty corner of a perspective correction is no place)
        if best.is_some_and(|(most, _)| room <= most) || map.now.kept(place(at)).is_none() {
            continue;
        }
        if room >= apart {
            return place(at);
        }
        // (the clearest, when too little of the photo shows for all of them)
        best = Some((room, place(at)));
    }
    best.map_or(middle, |(_, at)| at)
}

const COMMAND: &str = "view.pixelPins";

fn place(v: &Value) -> Result<[f32; 2], String> {
    serde_json::from_value::<[f32; 2]>(v.clone())
        .ok()
        .filter(|at| at.iter().all(|v| (0.0..=1.0).contains(v)))
        .ok_or_else(|| format!("{COMMAND}: a place is [x, y], each from 0 to 1 across and down the photo as it is shown"))
}

/// The place among `pins` of the point `v` names.
fn named(pins: &[Pin], v: &Value) -> Result<usize, String> {
    let number = v.as_u64().ok_or_else(|| format!("{COMMAND}: name a point by its number"))?;
    pins.iter().position(|pin| u64::from(pin.number) == number).ok_or_else(|| format!("{COMMAND}: this photo has no point {number}"))
}

/// One change `view.pixelPins` was asked for.
enum Change<'a> {
    Add(&'a Value),
    Move(&'a Value),
    Remove(&'a Value),
    Clear,
}

fn change(p: &Value) -> Result<Option<Change<'_>>, String> {
    let given = |key: &str| p.get(key).filter(|v| !v.is_null());
    let clear = match given("clear") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| format!("{COMMAND}: `clear` must be true or false"))?,
    };
    let asked = [given("add").map(Change::Add), given("move").map(Change::Move), given("remove").map(Change::Remove), clear.then_some(Change::Clear)];
    let mut asked = asked.into_iter().flatten();
    let first = asked.next();
    if asked.next().is_some() {
        return Err(format!("{COMMAND}: one change at a time: add, move, remove or clear"));
    }
    Ok(first)
}

/// `view.pixelPins {add?: [x, y], move?: {point, at: [x, y]}, remove?: point, clear?: true}`: change the points pinned
/// on the active photo, one change at a time, and list them; with no params only list them. `add` also shows Pixel
/// Values, whose strip holds their rows. A bad value changes nothing.
pub(crate) fn command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let change = change(p)?;
    let photo = app.session.active().ok_or_else(|| format!("{COMMAND}: select a photo first"))?;
    let library = app.session.library_generation();
    let kept = |app: &LightcraftApp, at: &Value| {
        let at = place(at)?;
        let map = PinMap::new(app, photo)
            .ok_or_else(|| format!("{COMMAND}: the photo's perspective correction is still being worked out; try again in a moment"))?;
        map.now.kept(at).ok_or_else(|| format!("{COMMAND}: there is no photo at that place"))
    };
    if matches!(change, Some(Change::Add(_) | Change::Move(_))) && PinMap::new(app, photo).is_none() {
        // (the render that works it out)
        crate::panels::scopes::request(app, photo);
    }
    let mut added = None;
    let said = match change {
        None => None,
        Some(Change::Add(at)) => {
            if app.session.catalog.photo(photo).is_some_and(|ph| ph.is_video()) {
                return Err(format!("{COMMAND}: a video has no pixel values"));
            }
            let at = kept(app, at)?;
            let pins = app.ui.pixel_pins.of_mut(library, photo);
            // the lowest number that is free
            let number = (1..=MAX as u8).find(|n| pins.iter().all(|pin| pin.number != *n));
            let number = number.ok_or_else(|| format!("{COMMAND}: a photo can have {MAX} points at most"))?;
            pins.push(Pin { number, at });
            pins.sort_by_key(|pin| pin.number);
            app.ui.pixel_values = true;
            added = Some(number);
            Some(crate::i18n::tr_format!("Point {number} pinned", number = number))
        }
        Some(Change::Move(to)) => {
            let i = named(of(app, photo), &to["point"])?;
            let at = kept(app, &to["at"])?;
            app.ui.pixel_pins.of_mut(library, photo)[i].at = at;
            None
        }
        Some(Change::Remove(point)) => {
            let i = named(of(app, photo), point)?;
            let pin = app.ui.pixel_pins.of_mut(library, photo).remove(i);
            Some(crate::i18n::tr_format!("Point {number} removed", number = pin.number))
        }
        Some(Change::Clear) => {
            let pins = app.ui.pixel_pins.of_mut(library, photo);
            let any = !pins.is_empty();
            pins.clear();
            any.then(|| crate::i18n::tr("All points removed").to_string())
        }
    };
    if let Some(text) = said {
        app.ui.pixel_pins.said = Some((photo, text));
    }
    let mut out = list(app, photo);
    if let Some(number) = added {
        out["added"] = json!(number);
    }
    Ok(out)
}

/// The points of `photo` with their colours, as `view.pixelPins` answers. Asks for the render they are read from, so
/// the colours come without the Edit panel too; `updating` while the ones given are of an earlier state of the edit. A photo
/// that can't be rendered as it is now gives none.
fn list(app: &mut LightcraftApp, photo: PhotoId) -> Value {
    let pins = of(app, photo).to_vec();
    let wanted = if pins.is_empty() { None } else { crate::panels::scopes::request(app, photo) };
    let settled =
        |key: u64| app.renderer.scope_frame.as_ref().is_some_and(|f| f.photo == photo && f.key == key) || app.renderer.scope_render_failed(key);
    let map = if pins.is_empty() { None } else { PinMap::new(app, photo) };
    let points: Vec<Value> = pins
        .iter()
        .map(|pin| {
            let at = map.as_ref().and_then(|map| map.shown(pin));
            let color = match read(app, photo, map.as_ref(), pin) {
                Some(Reading::Color(rgb, space)) => Some((rgb, space)),
                _ => None,
            };
            json!({
                "point": pin.number,
                "at": at,
                "rgb": color.map(|(rgb, _)| rgb),
                "space": color.map(|(_, space)| space.id()),
                "values": color.map(|(rgb, space)| crate::panels::pixel_values::values_in(app.ui.pixel_format, rgb, &space.scope_space())),
            })
        })
        .collect();
    json!({"photo": photo.0, "format": app.ui.pixel_format, "updating": wanted.is_some_and(|key| !settled(key)), "points": points})
}
