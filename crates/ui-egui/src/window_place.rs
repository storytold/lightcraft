//! How large the app's window was and whether it was zoomed (macOS) / maximized, so that it opens
//! like that again. Kept with the settings (`ui.json`).
//!
//! The size is the window's as it is when neither zoomed nor full screen: a zoomed window opens
//! zoomed, and goes back to that size when it is un-zoomed. Full screen is not remembered (the
//! app opens as a window), and neither is where on the desktop the window was: the system places
//! it. A place can be on a display that is gone, and only the window system knows which
//! displays there are.
//!
//! Windows and Linux say whether a window is maximized. macOS says so only when the window opens
//! and when the app zooms it itself, so there the window's size is gone by as well (`Unsaid`): a
//! window is zoomed when the system said so, or when it was seen to come to fill its screen, and
//! for as long as it then keeps its size (or is fitted to another screen that it fills). That
//! is a judgement, and it errs to one side on purpose: whatever is in doubt is a window of the
//! size it has, which opens as large as it was left, and only the size it would have gone back
//! to is not kept. So it is with a zoom from the Window menu beside a Dock at the side of the
//! screen, or of a window already as wide as its screen. The other way round there is one case:
//! a window dragged out by hand until it is as wide as its screen and nearly as tall is taken
//! for zoomed, and opens filling the screen.
//!
//! This module only decides (what to remember from what the window reports, what to open with);
//! the desktop app builds its window from it and feeds it each frame.

use serde::{Deserialize, Serialize};

/// The size a window opens with when none is remembered, in points.
pub const DEFAULT_SIZE: [f32; 2] = [1600.0, 1000.0];
/// The smallest the window gets.
pub const MIN_SIZE: [f32; 2] = [900.0, 560.0];
/// No window is wider or taller than this: a larger number in the settings is not a size.
const MAX_SIDE: f32 = 16_384.0;
/// How long a size must stay as it is before it is remembered: a window that is being resized
/// or zoomed (which the system animates) passes through sizes it never rests at.
const SETTLED_SECONDS: f64 = 0.5;
/// A size that has stayed this long when the app quits is remembered too (an animation changes
/// it with every frame; a person who resizes and quits at once has let go of it by then).
const SETTLED_AT_EXIT_SECONDS: f64 = 0.15;
/// Two sizes this near each other, across and down, are one size (a size goes through the
/// screen's pixels and back).
const SAME_WITHIN: f32 = 1.5;
/// How much of its screen's height a zoomed window leaves to the system at most: the menu bar
/// (taller beside a camera housing) and a Dock along the bottom at its largest.
const SCREEN_KEPT_DOWN: f32 = 240.0;
/// A little longer than the wait, so that the frame asked for comes after it and not just before.
const LOOK_AGAIN_MARGIN_SECONDS: f64 = 0.05;
/// How long a window that has just left full screen is not looked at: the system animates the
/// way back, and not every way of leaving says that it is still under way.
const AFTER_FULL_SCREEN_SECONDS: f64 = 1.0;

/// How the window was.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlace {
    /// Its inner size while neither zoomed nor full screen, in points (of the system, not of
    /// the interface's own scale).
    pub size: [f32; 2],
    /// Zoomed (macOS) / maximized.
    #[serde(default)]
    pub zoomed: bool,
}

fn size_is_one(size: [f32; 2]) -> bool {
    size.iter().all(|s| s.is_finite() && (1.0..=MAX_SIDE).contains(s))
}

/// `size`, or the smallest the window gets where it is smaller (a window manager that does not
/// keep to the minimum, a script): what is remembered is always a size the window opens at.
fn at_least_min(size: [f32; 2]) -> [f32; 2] {
    [size[0].max(MIN_SIZE[0]), size[1].max(MIN_SIZE[1])]
}

fn same(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= SAME_WITHIN && (a[1] - b[1]).abs() <= SAME_WITHIN
}

/// Whether a window of `size` fills `screen` as a zoomed one does where the Dock is hidden or
/// along the bottom: from side to side, and down to what the system keeps.
fn fills(size: [f32; 2], screen: [f32; 2]) -> bool {
    size[0] >= screen[0] - SAME_WITHIN && size[1] >= screen[1] - SCREEN_KEPT_DOWN
}

/// Whether a window of `size` covers `screen` altogether, as one in full screen does.
fn covers(size: [f32; 2], screen: [f32; 2]) -> bool {
    size[0] >= screen[0] - SAME_WITHIN && size[1] >= screen[1] - SAME_WITHIN
}

impl WindowPlace {
    /// What the settings hold (which a person or another version may have written), as
    /// something a window can be: a size within bounds. `None` when the size is no size at all.
    pub fn checked(self) -> Option<WindowPlace> {
        size_is_one(self.size).then(|| WindowPlace { size: at_least_min(self.size), zoomed: self.zoomed })
    }

    /// Reads the window from the settings without letting it cost the rest of them: anything that
    /// is not a window as this version writes it (another shape, a hand edit) reads as nothing
    /// remembered, where a strict reading would have the whole file taken for damaged.
    pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<WindowPlace>, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        Ok(serde_json::from_value::<Option<WindowPlace>>(value).ok().flatten().and_then(WindowPlace::checked))
    }
}

/// What the window reports in one frame, in the system's points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    /// The size of what it shows.
    pub size: Option<[f32; 2]>,
    /// The size of the screen it is on.
    pub screen: Option<[f32; 2]>,
    /// Where the window is on the desktop with its frame (its outer top left corner and size), when the system says
    /// (Wayland doesn't).
    pub outer: Option<egui::Rect>,
    /// What the window system last said of its being zoomed / maximized.
    pub zoomed: bool,
    pub full_screen: bool,
    pub minimized: bool,
}

impl Seen {
    /// From what egui holds of the window: its `info`, the rectangle it draws in (`content`: the
    /// one size every platform reports, Wayland too) and the interface's own scale (`zoom`), by
    /// which egui's points differ from the system's.
    pub fn of(info: &egui::ViewportInfo, content: egui::Rect, zoom: f32) -> Seen {
        let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        let scaled = |v: egui::Vec2| [v.x * zoom, v.y * zoom];
        Seen {
            size: Some(scaled(content.size())).filter(|s| size_is_one(*s)),
            screen: info.monitor_size.map(scaled).filter(|s| size_is_one(*s)),
            outer: info.outer_rect.map(|r| r * zoom).filter(|r| r.min.is_finite() && size_is_one([r.width(), r.height()])),
            zoomed: info.maximized == Some(true),
            full_screen: info.fullscreen == Some(true),
            minimized: info.minimized == Some(true),
        }
    }
}

/// Follows the window from frame to frame and says what to remember of it.
#[derive(Debug)]
pub struct WindowWatch {
    /// A size the window has, and since when (seconds), until it has rested there long enough.
    resting: Option<(WindowPlace, f64)>,
    /// Whether the window system's word on being zoomed is kept up to date. On macOS it is only
    /// what was true when the window opened or the app last zoomed it itself (the top bar
    /// double-clicked): Window ▸ Zoom and a drag of the window's edge go unseen.
    told_live: bool,
    /// What the watch goes by where that word is not live.
    unsaid: Unsaid,
    /// The window was full screen when it was last seen.
    full_screen: bool,
    /// Until when (seconds) a window that has left full screen is not looked at.
    back_from_full_screen: Option<f64>,
}

/// Where the window system's word on being zoomed is not live: what the window is taken for.
/// It is zoomed on the system's word, or when it was seen to come to fill its screen, and for as
/// long as it then keeps the size it has zoomed. Anything else is a window: taking a window for
/// zoomed would open it larger than it was left, where taking a zoomed one for a window opens
/// it as large as it was.
#[derive(Debug, Default)]
struct Unsaid {
    /// The system's word at the last frame. When it changes, the app has zoomed or un-zoomed the
    /// window itself, and what it is taken for starts over from that.
    said: bool,
    taken: Taken,
}

#[derive(Clone, Copy, Debug, Default)]
enum Taken {
    /// Not seen yet (or let go of): the system's word says what it is.
    #[default]
    Unseen,
    /// A window, of this size when it was last seen.
    Window { size: [f32; 2] },
    /// Zoomed: at this size since then (seconds), on this screen; `rested` once it has stayed
    /// that size for a moment. Until then it may be on its way there (the system animates a
    /// zoom), and `size` is the largest it has been, across and down: on its way it only grows.
    Zoomed { size: [f32; 2], since: f64, screen: Option<[f32; 2]>, rested: bool },
}

impl Default for WindowWatch {
    fn default() -> Self {
        WindowWatch::told_live(!cfg!(target_os = "macos"))
    }
}

impl WindowWatch {
    /// A watch on a platform where the window system's word on being zoomed is live, or not.
    pub fn told_live(told_live: bool) -> WindowWatch {
        WindowWatch { resting: None, told_live, unsaid: Unsaid::default(), full_screen: false, back_from_full_screen: None }
    }

    /// The window is `seen` at time `now` (seconds), and `remembered` is what the settings hold:
    /// returns what they should hold from now on. Whether the window is zoomed is taken at
    /// once; a size only once the window has rested at it for a moment. A minimized or
    /// full-screen window changes nothing, nor does one that has only just left full screen.
    pub fn note(&mut self, remembered: Option<WindowPlace>, seen: &Seen, now: f64) -> Option<WindowPlace> {
        if seen.full_screen {
            self.full_screen = true;
            self.back_from_full_screen = None;
            self.let_go();
            return remembered;
        }
        if std::mem::take(&mut self.full_screen) {
            self.back_from_full_screen = Some(now + AFTER_FULL_SCREEN_SECONDS);
        }
        if seen.minimized {
            self.back_from_full_screen = None;
            self.let_go();
            return remembered;
        }
        if self.back_from_full_screen.is_some_and(|until| now < until) {
            self.let_go();
            return remembered;
        }
        self.back_from_full_screen = None;
        let zoomed = if self.told_live { seen.zoomed } else { self.taken_for_zoomed(seen, now) };
        if zoomed {
            // (its size now is the screen's, not the window's own: the size it goes back to stays)
            self.resting = None;
            return Some(WindowPlace { size: remembered.map_or(DEFAULT_SIZE, |r| r.size), zoomed: true });
        }
        let Some(size) = seen.size else {
            self.resting = None;
            return remembered;
        };
        if seen.screen.is_some_and(|screen| covers(size, screen)) {
            // (no window of its own size covers its screen: full screen, though nothing says so)
            self.resting = None;
            return remembered;
        }
        let place = WindowPlace { size: at_least_min(size), zoomed: false };
        if Some(place) == remembered {
            self.resting = None;
            return remembered;
        }
        match self.resting {
            Some((resting, since)) if resting == place => {
                if now - since >= SETTLED_SECONDS {
                    self.resting = None;
                    return Some(place);
                }
            }
            _ => self.resting = Some((place, now)),
        }
        // (meanwhile only what is certain: the window is not zoomed)
        remembered.map(|r| WindowPlace { zoomed: false, ..r })
    }

    /// Lets go of whatever has not rested yet: nothing waits (and wakes the app) while the
    /// window is not one to look at. A window taken for zoomed stays that, at the size it was
    /// last seen at.
    fn let_go(&mut self) {
        self.resting = None;
        if let Taken::Zoomed { rested, .. } = &mut self.unsaid.taken {
            *rested = true;
        }
    }

    /// Whether the window is zoomed, where the window system does not keep saying (`Unsaid`).
    fn taken_for_zoomed(&mut self, seen: &Seen, now: f64) -> bool {
        let Some(size) = seen.size else {
            // (nothing to go by in this frame: as it was taken, or by the system's word if it
            // was never seen)
            self.let_go();
            return match self.unsaid.taken {
                Taken::Unseen => seen.zoomed,
                taken => matches!(taken, Taken::Zoomed { .. }),
            };
        };
        let zoomed_now = Taken::Zoomed { size, since: now, screen: seen.screen, rested: false };
        let fills_its_screen = |size: [f32; 2]| seen.screen.is_some_and(|screen| fills(size, screen));
        self.unsaid.taken = if matches!(self.unsaid.taken, Taken::Unseen) || seen.zoomed != self.unsaid.said {
            if seen.zoomed { zoomed_now } else { Taken::Window { size } }
        } else {
            match self.unsaid.taken {
                // it comes to fill its screen: zoomed from the Window menu
                Taken::Window { size: was } if fills_its_screen(size) && !fills_its_screen(was) => zoomed_now,
                Taken::Window { .. } | Taken::Unseen => Taken::Window { size },
                Taken::Zoomed { size: at, since, screen, rested } => {
                    // (at one size for a moment: rested, whether or not a frame came to see it)
                    let rested = rested || now - since >= SETTLED_SECONDS;
                    let other_screen = seen.screen.is_some() && screen != seen.screen;
                    if same(at, size) && (!other_screen || fills_its_screen(size)) {
                        // as it was (not carried, as large as it is, to a screen it does not fill)
                        Taken::Zoomed { size: at, since, screen, rested }
                    } else if !rested && !other_screen && size[0] >= at[0] - SAME_WITHIN && size[1] >= at[1] - SAME_WITHIN {
                        // on its way there: larger than it has been, and never smaller again
                        Taken::Zoomed { size: [size[0].max(at[0]), size[1].max(at[1])], since: now, screen, rested: false }
                    } else if rested && other_screen && fills_its_screen(size) {
                        // its screen changed (a display unplugged, another resolution) and it fills the new one
                        zoomed_now
                    } else {
                        // resized by its edge, or zoomed back from the Window menu
                        Taken::Window { size }
                    }
                }
            }
        };
        self.unsaid.said = seen.zoomed;
        matches!(self.unsaid.taken, Taken::Zoomed { .. })
    }

    /// How long until a size the window has will have rested long enough, if one is waiting: the
    /// app then looks again (nothing else may ask for a frame once the window is let go of).
    pub fn waits(&self, now: f64) -> Option<std::time::Duration> {
        let (since, wait) = match (self.back_from_full_screen, self.resting, self.unsaid.taken) {
            (Some(until), _, _) => (until - AFTER_FULL_SCREEN_SECONDS, AFTER_FULL_SCREEN_SECONDS),
            (None, Some((_, since)), _) | (None, None, Taken::Zoomed { since, rested: false, .. }) => (since, SETTLED_SECONDS),
            _ => return None,
        };
        let left = (wait - (now - since)).clamp(0.0, wait) + LOOK_AGAIN_MARGIN_SECONDS;
        Some(std::time::Duration::try_from_secs_f64(left).unwrap_or(std::time::Duration::from_secs(1)))
    }

    /// The app quits at time `now`: what the settings should hold. A size the window has rested
    /// at, if only briefly, is remembered; one it is passing through is not.
    pub fn at_exit(&mut self, remembered: Option<WindowPlace>, now: f64) -> Option<WindowPlace> {
        match self.resting.take() {
            Some((place, since)) if now - since >= SETTLED_AT_EXIT_SECONDS => Some(place),
            _ => remembered,
        }
    }
}

/// How long after the window is first seen it is maximized (Windows), and how long a first window waits after it is
/// shown before it is fitted: a frame or two, so that it is on its screen and the system has had its say.
const PLACE_AFTER_SECONDS: f64 = 0.1;
/// How long after asking the window is checked: the system animates a maximize.
const MAXIMIZE_CHECK_SECONDS: f64 = 0.6;
/// A maximized window this much of its screen across, and down, fills it (the taskbar, and the
/// borders Windows keeps off screen, take the rest).
const MAXIMIZED_ACROSS: f32 = 0.9;
const MAXIMIZED_DOWN: f32 = 0.75;
/// `zoom` when it is a usable interface zoom, else 1.
fn interface_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
}

/// The window's minimum in the system's points: [`MIN_SIZE`] is in the interface's, which `zoom` scales (at 2× a
/// 900 × 560 minimum holds the window to 1800 × 1120).
fn native_min(zoom: f32) -> [f32; 2] {
    [MIN_SIZE[0] * zoom, MIN_SIZE[1] * zoom]
}

/// When the window's minimum (at `zoom`) is larger than `room` (system points) on either side: the command that lowers
/// it to `room`, in the interface's points. Nothing when the minimum fits.
fn min_within(room: [f32; 2], zoom: f32) -> Vec<egui::ViewportCommand> {
    let min = native_min(zoom);
    if min[0] > room[0] || min[1] > room[1] {
        let lowered = [min[0].min(room[0]), min[1].min(room[1])];
        return vec![egui::ViewportCommand::MinInnerSize(egui::vec2(lowered[0] / zoom, lowered[1] / zoom))];
    }
    Vec::new()
}

/// The commands that resize the window to `fit` (system points) at interface `zoom`: a minimum larger than it (a small
/// screen, a zoomed interface) is lowered to it first.
fn fitted(fit: [f32; 2], zoom: f32) -> Vec<egui::ViewportCommand> {
    let mut told = min_within(fit, zoom);
    told.push(egui::ViewportCommand::InnerSize(egui::vec2(fit[0] / zoom, fit[1] / zoom)));
    told
}

/// What a first window leaves of its screen on each side, in system points, beyond its inner size: across, the
/// window's frame; down, its title bar and the desktop's bars (a taskbar of 40 to 48 points on Windows, a top bar and
/// panel on Linux desktops, the menu bar on macOS) — about what a 1920 × 1080 screen leaves around the 1000-point
/// default, which it keeps.
const FIRST_WINDOW_KEPT: [f32; 2] = [16.0, 80.0];
/// What the desktop keeps below a first window whose frame and place are known, in system points: a taskbar or panel
/// along the bottom (40 to 48 points on Windows); a bar above it is already in its place.
const TASKBAR_KEPT: f32 = 48.0;
/// How far below its screen's top, in system points, the top of a first window the system put there lies (a cascade
/// below the top): a place lower down may be on another screen.
const FIRST_WINDOW_TOP_WITHIN: f32 = 80.0;
/// The inner size a first window of inner `size` has room for on `screen` (system points) when its smallest height is
/// `min_height`. Across, and wherever the rule below doesn't hold, the room is estimated from the screen alone
/// ([`FIRST_WINDOW_KEPT`]). Down, where the system says where the window is with its frame (`outer`), the room is
/// counted from its outer top, with the frame it really has and a taskbar ([`TASKBAR_KEPT`]); the window keeps its
/// place, so its title bar stays where the system put it. That place is on the desktop, and egui doesn't say where the
/// screen starts on it, so it is taken for the screen's own only where a wrong guess costs little: its left within
/// the screen's width from zero, its top 0 to [`FIRST_WINDOW_TOP_WITHIN`] points down, and leaving at least
/// `min_height`. Every screen left of, above or below the first, and one to the right that is not wider than it, fails
/// this. One to the right that is wider and whose top lies 0 to 80 points lower than the first one's still passes:
/// the window there opens shorter than its room by at most that offset. The place across is never used.
fn first_window_room(outer: Option<egui::Rect>, size: [f32; 2], screen: [f32; 2], min_height: f32) -> [f32; 2] {
    let estimated = [screen[0] - FIRST_WINDOW_KEPT[0], screen[1] - FIRST_WINDOW_KEPT[1]];
    let Some(outer) = outer else {
        return estimated;
    };
    let at = outer.min.y;
    let frame = outer.height() - size[1];
    let down = screen[1] - at - frame.max(0.0) - TASKBAR_KEPT;
    let across = (0.0..screen[0]).contains(&outer.min.x);
    let placed_here = across && (0.0..=FIRST_WINDOW_TOP_WITHIN).contains(&at) && frame >= -SAME_WITHIN && frame < screen[1];
    if placed_here && down >= min_height { [estimated[0], down] } else { estimated }
}

/// A window remembered larger than its screen is fitted to this much of it.
const FIT_TO_SCREEN: f32 = 0.9;
/// How long a window that can't be placed by (unseen, hidden, its screen unknown, full screen or minimized) is waited
/// for: from the first pass while it has never been usable since it showed, from its first usable pass after the show
/// once it has. A usable pass is never out of time: the waits that follow it (the settle time, the maximize check) are
/// short and run from it, so a slow first paint doesn't use them up.
const PLACE_WITHIN_SECONDS: f64 = 5.0;

/// The window as it first shows. On Windows a window built maximized could open
/// covering half the screen while the system took it for maximized: its maximize button then
/// restored it, smaller. So there it opens at its remembered size and is maximized once it is on its
/// screen ([`StartPlace::new`] with `maximize_after`); if it then says it is maximized but doesn't
/// fill its screen, it is restored and maximized again, once. A window remembered larger than the
/// screen it opens on (a display unplugged, a smaller one, another scale) is fitted to that screen.
#[derive(Debug)]
pub struct StartPlace {
    /// Maximize once the window shows.
    maximize: bool,
    /// When it was asked to (seconds), and whether it has been asked again.
    asked: Option<f64>,
    retried: bool,
    /// When the window first showed, and when it was first looked at.
    shown: Option<f64>,
    /// A first launch: the size eframe's first pass saw, the one the window was built at (system points).
    built: Option<[f32; 2]>,
    first_step: Option<f64>,
    done: bool,
    /// The size it was remembered at (system points), before the system or eframe fitted it to its screen.
    remembered: Option<[f32; 2]>,
    /// Nothing was remembered: it was built at [`DEFAULT_SIZE`] (a first launch).
    first_launch: bool,
}

impl StartPlace {
    /// `maximize_after`: the window was built at its size and should be maximized once it shows.
    pub fn new(maximize_after: bool) -> StartPlace {
        StartPlace {
            maximize: maximize_after,
            asked: None,
            retried: false,
            shown: None,
            built: None,
            first_step: None,
            done: false,
            remembered: None,
            first_launch: false,
        }
    }

    /// The size the window was remembered at and built with (`size`, system points; `None` when nothing was
    /// remembered and it was built at [`DEFAULT_SIZE`]). A remembered size larger than its screen is fitted to it,
    /// even when eframe clamped the window to the whole screen before it was first seen. A first launch is fitted only
    /// where the system has said nothing (`first_window`).
    pub fn remembered(mut self, size: Option<[f32; 2]>) -> StartPlace {
        self.first_launch = size.is_none();
        self.remembered = size.filter(|s| s.iter().all(|v| v.is_finite()));
        self
    }

    /// Whether there is nothing more to do.
    pub fn done(&self) -> bool {
        self.done
    }

    /// The window is `seen` at time `now` (seconds), with the interface zoomed by `zoom`: what to
    /// tell it.
    pub fn step(&mut self, seen: &Seen, now: f64, zoom: f32) -> Vec<egui::ViewportCommand> {
        if self.done {
            return Vec::new();
        }
        self.first_step.get_or_insert(now);
        // (not shown yet, its screen unknown, full screen or minimized: wait, but not for ever)
        let usable = !seen.full_screen && !seen.minimized;
        let (true, Some(size), Some(screen)) = (usable, seen.size, seen.screen) else {
            self.out_of_time(now);
            return Vec::new();
        };
        if self.first_launch && !self.maximize {
            return self.first_window(seen, size, screen, now, zoom);
        }
        let shown = *self.shown.get_or_insert(now);
        if !self.maximize {
            self.done = true;
            if seen.zoomed {
                return Vec::new();
            }
            // a size the person chose: fitted to nine tenths of this screen only when it is larger than the screen (a
            // display unplugged, a smaller one, another scale); `seen` is in the system's points, the commands in the
            // interface's
            let larger = |s: [f32; 2]| s[0] > screen[0] + SAME_WITHIN || s[1] > screen[1] + SAME_WITHIN;
            if !larger(size) && !self.remembered.is_some_and(larger) {
                return Vec::new();
            }
            let zoom = interface_zoom(zoom);
            let min = native_min(zoom);
            let side = |i: usize| (screen[i] * FIT_TO_SCREEN).max(min[i]).min(screen[i]);
            return fitted([side(0), side(1)], zoom);
        }
        let fills = size[0] >= screen[0] * MAXIMIZED_ACROSS && size[1] >= screen[1] * MAXIMIZED_DOWN;
        match self.asked {
            None if now - shown >= PLACE_AFTER_SECONDS => {
                self.asked = Some(now);
                // a screen smaller than the window's minimum lowers it first, or the maximized window would stay wider
                let mut told = min_within(screen, interface_zoom(zoom));
                told.push(egui::ViewportCommand::Maximized(true));
                told
            }
            None => Vec::new(),
            Some(at) if now - at < MAXIMIZE_CHECK_SECONDS => Vec::new(),
            Some(_) if seen.zoomed && fills => {
                self.done = true;
                Vec::new()
            }
            Some(_) if !self.retried => {
                // maximized in name only (or not at all): restore it, and maximize it again
                self.retried = true;
                self.asked = Some(now);
                vec![egui::ViewportCommand::Maximized(false), egui::ViewportCommand::Maximized(true)]
            }
            Some(_) => {
                self.done = true;
                Vec::new()
            }
        }
    }

    /// A first launch (built at [`DEFAULT_SIZE`], which eframe clamps to the largest screen), seen at `size` on `screen`
    /// at time `now`. The room the screen leaves ([`FIRST_WINDOW_KEPT`]) is an estimate, used only where the system has
    /// said nothing. eframe's first pass runs before the first paint and before it shows the window, so that pass only
    /// records the size the window was built at; the wait starts at the next pass, which comes after the show. At the
    /// first pass [`PLACE_AFTER_SECONDS`] after that, a size other than the built one is the system's or the person's
    /// (a work area, a tile, a drag): nothing is sent. A window still at the built size has each side fitted to the
    /// default or the room, whichever is smaller, kept above the minimum and within the screen: 1366 × 768 opens
    /// 1350 × 688, 2048 × 1000 opens 1600 × 920, 1920 × 1080 keeps 1600 × 1000. The room down is counted from where the
    /// window is ([`first_window_room`]) when the system says and that place can be read, so that a window placed a
    /// little lower keeps clear of the taskbar.
    fn first_window(&mut self, seen: &Seen, size: [f32; 2], screen: [f32; 2], now: f64, zoom: f32) -> Vec<egui::ViewportCommand> {
        let Some(built) = self.built else {
            self.built = Some(size);
            return Vec::new();
        };
        let shown = *self.shown.get_or_insert(now);
        if now - shown < PLACE_AFTER_SECONDS {
            return Vec::new();
        }
        self.done = true;
        // (the app asked for the default, which eframe lowers at most to the screen: a smaller or larger side is the
        // system's, also when it gave its size before the screen was known, as Wayland does)
        let not_asked = (0..2).any(|i| size[i] + SAME_WITHIN < DEFAULT_SIZE[i].min(screen[i]) || size[i] > DEFAULT_SIZE[i] + SAME_WITHIN);
        if seen.zoomed || not_asked || !same(size, built) {
            return Vec::new();
        }
        let zoom = interface_zoom(zoom);
        let min = native_min(zoom);
        let room = first_window_room(seen.outer, size, screen, min[1]);
        let side = |i: usize| DEFAULT_SIZE[i].min(room[i]).max(min[i]).min(screen[i]);
        let fit = [side(0), side(1)];
        // (never larger than the window is on a side, as a zoomed minimum would make it: that size stands)
        if same(fit, size) || (0..2).any(|i| fit[i] > size[i] + SAME_WITHIN) {
            return Vec::new();
        }
        fitted(fit, zoom)
    }

    /// A pass with nothing to place by (the window is hidden: its size is stale) at time `now`: the time limit
    /// still runs, so a window kept hidden ends the placement and stops asking to be looked at.
    pub fn idle(&mut self, now: f64) {
        if !self.done {
            self.out_of_time(now);
        }
    }

    /// At a pass that can't be placed by: the placement is done once the window has been waited for longer than it may;
    /// the clock starts at the first usable pass after the show, or at the first pass while there has been none.
    fn out_of_time(&mut self, now: f64) {
        let first = *self.first_step.get_or_insert(now);
        if now - self.shown.unwrap_or(first) > PLACE_WITHIN_SECONDS {
            self.done = true;
        }
    }

    /// When to look again while it waits (the app may have nothing else to draw).
    pub fn waits(&self) -> Option<std::time::Duration> {
        (!self.done).then(|| std::time::Duration::from_millis(100))
    }
}

#[cfg(test)]
mod tests;
