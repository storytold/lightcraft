//! Our own vector icons, drawn in code on a 20×20 design grid (1.5 px strokes, rounded caps).
//! Original work (see assets/ATTRIBUTION.md) — not derived from any third-party icon set.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, craft::ui::contract::MemoProps)]
pub enum Icon {
    Sidebar,
    Back,
    Forward,
    Search,
    Filter,
    Bell,
    Share,
    Help,
    Cloud,
    Sliders,
    Crop,
    LockClosed,
    LockOpen,
    Eraser,
    Mask,
    Eye,
    /// Eye with a slash (hidden).
    EyeOff,
    Presets,
    Versions,
    Activity,
    More,
    Tag,
    Info,
    GridPhoto,
    GridSquare,
    Single,
    Compare,
    Survey,
    Sort,
    Star,
    StarFilled,
    Circle,
    FlagPick,
    /// The Pick flag a photo carries: pennant filled, so a pick reads at a glance (#1013). The
    /// outlined [`Icon::FlagPick`] stays for buttons and filters.
    FlagPickFilled,
    FlagReject,
    Gear,
    Filmstrip,
    BeforeAfter,
    ChevronDown,
    ChevronRight,
    ChevronLeft,
    ChevronUp,
    ChevronDoubleLeft,
    ChevronDoubleRight,
    Plus,
    Minus,
    Album,
    SmartAlbum,
    Stack,
    Folder,
    /// A drag handle: two columns of three dots.
    Grip,
    /// Edit (a pencil).
    Pencil,
    Photos,
    Clock,
    Calendar,
    Trash,
    Curve,
    ProfileGrid,
    Close,
    Check,
    Brush,
    Linear,
    Radial,
    Sky,
    Subject,
    Picker,
    Rotate,
    /// A curved line with an arrow at both ends: drag to rotate, either way (the crop tool's pointer).
    RotateDrag,
    Flip,
    Invert,
    /// Two overlapping discs, all filled: the mask grows by the new part.
    MaskAdd,
    /// A disc with a bite taken out by a second, outlined one: the new part is cut away.
    MaskSubtract,
    /// Two outlined discs with the overlap filled: only where both apply.
    MaskIntersect,
    Dots,
    Video,
    Heart,
    Edited,
    /// Targeted adjustment: a ring with a centre dot.
    Target,
    /// Community chat (opens the ArtCraft Discord): a speech bubble with three dots. Our own
    /// generic drawing, not any service's logo.
    Chat,
    /// Face boxes on/off: four corner brackets round a small face.
    FaceBox,
    /// Play (a triangle pointing right).
    Play,
    /// Pause (two bars).
    Pause,
    /// Colour grading, all three wheels: three small circles.
    GradeAll,
    /// Colour grading, shadows wheel: a filled circle.
    GradeShadows,
    /// Colour grading, midtones wheel: a half-filled circle.
    GradeMidtones,
    /// Colour grading, highlights wheel: an open circle with rays.
    GradeHighlights,
    /// Colour grading, global wheel (all tones at once): three dots inside one ring.
    GradeGlobal,
    /// Appearance Mode ▸ Auto (follow the system): a monitor on its stand.
    Monitor,
    /// Second display: a monitor on its stand with a vector-drawn numeral 2.
    SecondWindow,
    /// Appearance Mode ▸ Light: a sun (a disc with eight rays).
    Sun,
    /// Appearance Mode ▸ Dark: a crescent moon.
    Moon,
    /// Map pin / Location marker.
    MapPin,
    /// A render failed: a triangle with an exclamation mark.
    Warning,
    /// A virtual copy: a page with a folded corner.
    VirtualCopy,
    /// Turn the photo a quarter turn to the left: an open circle with an arrowhead pointing counter-clockwise.
    RotateLeft,
    /// Turn the photo a quarter turn to the right: [`Icon::RotateLeft`] mirrored.
    RotateRight,
    /// Mirror the photo left to right: two triangles either side of a vertical dashed axis.
    FlipHorizontal,
    /// Mirror the photo top to bottom: two triangles either side of a horizontal dashed axis.
    FlipVertical,
    /// Swap the crop's orientation: a portrait and a landscape frame with a small turn arrow.
    SwapAspect,
    /// Auto Fix (#4856): a magic wand, a diagonal stick with sparkles round its tip.
    Wand,
}

/// The circles of the mask Add, Subtract and Intersect icons: their radius and their centres' x.
const PAIR_R: f32 = 5.75;
const PAIR_L: f32 = 7.75;
const PAIR_R_X: f32 = 12.25;

struct Pen<'a> {
    p: &'a Painter,
    r: Rect,
    s: Stroke,
    k: f32,
    /// (cos, sin) of a turn about the grid's centre, clockwise on screen ([`paint_turned`]).
    turn: Option<(f32, f32)>,
}

impl Pen<'_> {
    fn pt(&self, x: f32, y: f32) -> Pos2 {
        let (x, y) = match self.turn {
            Some((c, s)) => (10.0 + (x - 10.0) * c - (y - 10.0) * s, 10.0 + (x - 10.0) * s + (y - 10.0) * c),
            None => (x, y),
        };
        pos2(self.r.min.x + x * self.k, self.r.min.y + y * self.k)
    }
    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        self.p.add(Shape::line(v, self.s));
    }
    fn closed(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        self.p.add(Shape::closed_line(v, self.s));
    }
    fn fill(&self, pts: &[(f32, f32)], c: Color32) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        self.p.add(Shape::convex_polygon(v, c, Stroke::NONE));
    }
    fn circle(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.pt(x, y), r * self.k, self.s);
    }
    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.pt(x, y), r * self.k, self.s.color);
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, round: f32) {
        self.p.rect_stroke(Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1)), round * self.k, self.s, egui::StrokeKind::Middle);
    }
    fn rect_fill(&self, x0: f32, y0: f32, x1: f32, y1: f32, round: f32) {
        self.p.rect_filled(Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1)), round * self.k, self.s.color);
    }
    /// Points around a circle, for the mask icons, which draw every circle from the same points so that filled and
    /// outlined circles come out the same size.
    fn round(&self, cx: f32, cy: f32, r: f32) -> Vec<Pos2> {
        (0..48)
            .map(|i| {
                let a = i as f32 * std::f32::consts::TAU / 48.0;
                self.pt(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    }
    fn ring(&self, cx: f32, cy: f32, r: f32) {
        self.p.add(Shape::closed_line(self.round(cx, cy, r), self.s));
    }
    fn disc(&self, cx: f32, cy: f32, r: f32) {
        self.p.add(Shape::convex_polygon(self.round(cx, cy, r), self.s.color, Stroke::NONE));
    }
    fn arc(&self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
        let n = 24;
        let v: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        self.line(&v);
    }
}

fn star_pts(cx: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
    (0..10)
        .map(|i| {
            let a = (-90.0 + i as f32 * 36.0f32).to_radians();
            let rr = if i % 2 == 0 { r } else { r * 0.45 };
            (cx + rr * a.cos(), cy + rr * a.sin())
        })
        .collect()
}

/// A four-pointed sparkle round (`cx`, `cy`): points of radius `r` up, right, down and left,
/// pinched to a third of it between them.
fn sparkle_pts(cx: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
    (0..8)
        .map(|i| {
            let a = (-90.0 + i as f32 * 45.0f32).to_radians();
            let rr = if i % 2 == 0 { r } else { r * 0.3 };
            (cx + rr * a.cos(), cy + rr * a.sin())
        })
        .collect()
}

/// Paint `icon` centred in `rect` (square area used) with `color`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    paint_with(p, rect, icon, color, None);
}

/// [`paint`], turned `radians` clockwise about its centre. Only for icons drawn with lines, arcs
/// and circles (rectangles stay square to the screen).
pub fn paint_turned(p: &Painter, rect: Rect, icon: Icon, color: Color32, radians: f32) {
    paint_with(p, rect, icon, color, Some((radians.cos(), radians.sin())));
}

fn paint_with(p: &Painter, rect: Rect, icon: Icon, color: Color32, turn: Option<(f32, f32)>) {
    let side = rect.width().min(rect.height());
    // All disclosure and navigation chevrons share a 16-point size and stroke.
    let side = if matches!(
        icon,
        Icon::Back
            | Icon::Forward
            | Icon::ChevronDown
            | Icon::ChevronUp
            | Icon::ChevronLeft
            | Icon::ChevronRight
            | Icon::ChevronDoubleLeft
            | Icon::ChevronDoubleRight
    ) {
        side.min(16.0)
    } else {
        side
    };
    let r = Rect::from_center_size(rect.center(), vec2(side, side));
    let k = side / 20.0;
    let pen = Pen { p, r, s: Stroke::new((1.5 * k).max(1.0), color), k, turn };
    use Icon::*;
    match icon {
        Sidebar => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.5);
            pen.line(&[(8.0, 4.0), (8.0, 16.0)]);
        }
        Monitor => {
            pen.rect(2.5, 3.5, 17.5, 13.5, 1.5);
            pen.line(&[(10.0, 13.5), (10.0, 16.5)]);
            pen.line(&[(6.5, 16.5), (13.5, 16.5)]);
        }
        SecondWindow => {
            pen.rect(1.5, 2.0, 18.5, 15.0, 1.5);
            pen.line(&[(10.0, 15.0), (10.0, 18.0)]);
            pen.line(&[(6.0, 18.0), (14.0, 18.0)]);
            pen.line(&[(7.5, 6.5), (8.5, 5.0), (11.5, 5.0), (12.5, 6.5), (12.5, 8.0), (7.5, 12.0), (12.5, 12.0)]);
        }
        Sun => {
            pen.circle(10.0, 10.0, 3.2);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                let (c, s) = (a.cos(), a.sin());
                pen.line(&[(10.0 + 5.4 * c, 10.0 + 5.4 * s), (10.0 + 7.4 * c, 10.0 + 7.4 * s)]);
            }
        }
        Moon => {
            // outer arc of the disc, then the inner arc of the bite, meeting at the horns
            pen.arc(10.0, 10.0, 6.5, 2.9, 263.8);
            pen.arc(13.4, 6.4, 5.0, 214.9, 51.8);
        }
        MapPin => {
            pen.circle(10.0, 7.5, 4.0);
            pen.line(&[(6.5, 9.5), (10.0, 17.0), (13.5, 9.5)]);
            pen.circle(10.0, 7.5, 1.5);
        }
        Search => {
            pen.circle(8.5, 8.5, 5.0);
            pen.line(&[(12.2, 12.2), (16.5, 16.5)]);
        }
        Filter => pen.closed(&[(3.0, 4.0), (17.0, 4.0), (11.5, 10.5), (11.5, 16.0), (8.5, 14.5), (8.5, 10.5)]),
        Bell => {
            pen.line(&[(5.0, 14.0), (5.0, 9.0)]);
            pen.arc(10.0, 9.0, 5.0, 180.0, 360.0);
            pen.line(&[(15.0, 9.0), (15.0, 14.0)]);
            pen.line(&[(3.5, 14.0), (16.5, 14.0)]);
            pen.arc(10.0, 15.5, 1.8, 0.0, 180.0);
        }
        Share => {
            pen.line(&[(6.0, 8.0), (4.0, 8.0), (4.0, 17.0), (16.0, 17.0), (16.0, 8.0), (14.0, 8.0)]);
            pen.line(&[(10.0, 12.0), (10.0, 2.5)]);
            pen.line(&[(6.5, 6.0), (10.0, 2.5), (13.5, 6.0)]);
        }
        Help => {
            pen.circle(10.0, 10.0, 7.5);
            pen.arc(10.0, 8.0, 2.5, 180.0, 400.0);
            pen.line(&[(10.0, 10.5), (10.0, 11.8)]);
            pen.dot(10.0, 14.2, 0.9);
        }
        Cloud => {
            pen.arc(7.0, 11.5, 3.5, 90.0, 270.0);
            pen.arc(10.5, 8.5, 4.5, 190.0, 340.0);
            pen.arc(14.0, 11.8, 3.2, 270.0, 450.0);
            pen.line(&[(7.0, 15.0), (14.0, 15.0)]);
        }
        Sliders => {
            for (y, x) in [(5.0, 12.0), (10.0, 7.0), (15.0, 13.0)] {
                pen.line(&[(3.0, y), (x - 2.0, y)]);
                pen.line(&[(x + 2.0, y), (17.0, y)]);
                pen.circle(x, y, 2.0);
            }
        }
        Crop => {
            pen.line(&[(6.0, 2.5), (6.0, 14.0), (17.5, 14.0)]);
            pen.line(&[(2.5, 6.0), (14.0, 6.0), (14.0, 17.5)]);
            pen.line(&[(15.5, 2.0), (17.5, 4.0), (15.5, 6.0)]);
        }
        LockClosed | LockOpen => {
            pen.rect(3.5, 9.0, 16.5, 17.5, 1.8);
            pen.dot(10.0, 12.5, 1.1);
            pen.line(&[(10.0, 12.5), (10.0, 14.5)]);
            let closed = icon == LockClosed;
            let x = if closed { 10.0 } else { 6.0 };
            pen.arc(x, 5.5, 3.5, 180.0, 360.0);
            pen.line(&[(x + 3.5, 5.5), (x + 3.5, 9.0)]);
            if closed {
                pen.line(&[(x - 3.5, 5.5), (x - 3.5, 9.0)]);
            }
        }
        Eraser => {
            pen.closed(&[(3.0, 12.0), (10.0, 5.0), (16.0, 11.0), (11.0, 16.0), (7.0, 16.0)]);
            pen.line(&[(6.5, 8.5), (12.5, 14.5)]);
            pen.line(&[(7.0, 17.5), (17.0, 17.5)]);
        }
        Mask => {
            pen.circle(10.0, 10.0, 7.0);
            for i in 0..5 {
                for j in 0..5 {
                    let (x, y) = (5.0 + i as f32 * 2.5, 5.0 + j as f32 * 2.5);
                    if (x - 10.0).hypot(y - 10.0) < 5.8 {
                        pen.dot(x, y, 0.6);
                    }
                }
            }
        }
        Eye => {
            pen.arc(10.0, 16.0, 9.0, 212.0, 328.0);
            pen.arc(10.0, 4.0, 9.0, 32.0, 148.0);
            pen.circle(10.0, 10.0, 2.5);
        }
        GradeAll => {
            pen.circle(10.0, 6.0, 3.2);
            pen.circle(5.5, 13.5, 3.2);
            pen.circle(14.5, 13.5, 3.2);
        }
        GradeShadows => {
            pen.circle(10.0, 10.0, 6.0);
            pen.dot(10.0, 10.0, 6.0);
        }
        GradeMidtones => {
            pen.circle(10.0, 10.0, 6.0);
            let half: Vec<(f32, f32)> = (0..=12)
                .map(|i| {
                    let a = (90.0 + 180.0 * i as f32 / 12.0).to_radians();
                    (10.0 + 6.0 * a.cos(), 10.0 + 6.0 * a.sin())
                })
                .collect();
            pen.fill(&half, pen.s.color);
        }
        GradeHighlights => {
            pen.circle(10.0, 10.0, 4.0);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                pen.line(&[(10.0 + 6.0 * a.cos(), 10.0 + 6.0 * a.sin()), (10.0 + 8.0 * a.cos(), 10.0 + 8.0 * a.sin())]);
            }
        }
        GradeGlobal => {
            pen.circle(10.0, 10.0, 7.0);
            pen.dot(10.0, 7.0, 1.6);
            pen.dot(7.2, 12.0, 1.6);
            pen.dot(12.8, 12.0, 1.6);
        }
        EyeOff => {
            pen.arc(10.0, 16.0, 9.0, 212.0, 328.0);
            pen.arc(10.0, 4.0, 9.0, 32.0, 148.0);
            pen.circle(10.0, 10.0, 2.5);
            pen.line(&[(3.5, 3.5), (16.5, 16.5)]);
        }
        Presets => {
            pen.circle(8.0, 8.0, 5.0);
            pen.circle(12.0, 12.0, 5.0);
        }
        Versions => {
            pen.rect(5.0, 3.0, 17.0, 13.0, 1.5);
            pen.line(&[(3.0, 6.0), (3.0, 16.0), (14.0, 16.0)]);
        }
        Activity => {
            pen.circle(10.0, 10.0, 7.0);
            pen.line(&[(10.0, 6.0), (10.0, 10.0), (13.0, 12.0)]);
        }
        More | Dots => {
            for x in [5.0, 10.0, 15.0] {
                pen.dot(x, 10.0, 1.3);
            }
        }
        Grip => {
            for x in [7.0, 13.0] {
                for y in [4.5, 10.0, 15.5] {
                    pen.dot(x, y, 1.3);
                }
            }
        }
        Tag => {
            pen.closed(&[(3.0, 3.5), (10.0, 3.5), (17.0, 10.5), (10.5, 17.0), (3.0, 10.0)]);
            pen.dot(7.0, 7.5, 1.2);
        }
        Info => {
            pen.circle(10.0, 10.0, 7.5);
            pen.line(&[(10.0, 9.0), (10.0, 14.0)]);
            pen.dot(10.0, 6.3, 0.9);
        }
        Warning => {
            pen.closed(&[(10.0, 3.0), (17.5, 16.5), (2.5, 16.5)]);
            pen.line(&[(10.0, 8.0), (10.0, 11.8)]);
            pen.dot(10.0, 14.1, 0.9);
        }
        Wand => {
            // the stick, from the bottom left up to its tip, with a band just below the tip
            pen.line(&[(3.5, 16.5), (11.5, 8.5)]);
            pen.line(&[(9.6, 8.6), (11.4, 10.4)]);
            // sparkles: a large one past the tip, two small ones either side
            for (cx, cy, r) in [(14.5, 5.5, 3.6), (17.2, 11.0, 1.8), (8.8, 3.4, 1.8)] {
                let pts = sparkle_pts(cx, cy, r);
                for i in 0..8 {
                    pen.fill(&[(cx, cy), pts[i], pts[(i + 1) % 8]], color);
                }
            }
        }
        VirtualCopy => {
            // a page whose top right corner is folded down
            pen.line(&[(11.0, 3.0), (5.0, 3.0), (5.0, 17.0), (15.0, 17.0), (15.0, 7.0)]);
            pen.line(&[(11.0, 3.0), (15.0, 7.0), (11.0, 7.0), (11.0, 3.0)]);
        }
        GridPhoto => {
            pen.rect_fill(3.0, 4.0, 10.0, 9.5, 0.5);
            pen.rect_fill(11.0, 4.0, 17.0, 9.5, 0.5);
            pen.rect_fill(3.0, 10.5, 8.0, 16.0, 0.5);
            pen.rect_fill(9.0, 10.5, 17.0, 16.0, 0.5);
        }
        GridSquare => {
            pen.rect_fill(3.5, 4.0, 9.5, 9.5, 0.5);
            pen.rect_fill(10.5, 4.0, 16.5, 9.5, 0.5);
            pen.rect_fill(3.5, 10.5, 9.5, 16.0, 0.5);
            pen.rect_fill(10.5, 10.5, 16.5, 16.0, 0.5);
        }
        Single => pen.rect_fill(3.0, 5.0, 17.0, 15.0, 0.5),
        Survey => {
            pen.rect(2.5, 3.5, 9.0, 9.0, 1.0);
            pen.rect(11.0, 3.5, 17.5, 9.0, 1.0);
            pen.rect(2.5, 11.0, 9.0, 16.5, 1.0);
            pen.rect(11.0, 11.0, 17.5, 16.5, 1.0);
        }
        Compare => {
            pen.rect_fill(2.0, 5.0, 8.8, 15.0, 0.5);
            pen.rect_fill(11.2, 5.0, 18.0, 15.0, 0.5);
        }
        Sort => {
            pen.line(&[(3.0, 5.0), (17.0, 5.0)]);
            pen.line(&[(3.0, 10.0), (13.0, 10.0)]);
            pen.line(&[(3.0, 15.0), (9.0, 15.0)]);
        }
        Star => pen.closed(&star_pts(10.0, 10.5, 7.5)),
        StarFilled => {
            let pts = star_pts(10.0, 10.5, 7.5);
            // convex fan: fill triangles from the centre
            for i in 0..10 {
                let a = pts[i];
                let b = pts[(i + 1) % 10];
                pen.fill(&[(10.0, 10.5), a, b], color);
            }
        }
        Circle => pen.circle(10.0, 10.0, 6.0),
        FlagPick => {
            pen.line(&[(5.0, 17.0), (5.0, 3.5)]);
            pen.closed(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)]);
        }
        FlagPickFilled => {
            pen.line(&[(5.0, 17.0), (5.0, 3.5)]);
            // the notched pennant is concave: two convex halves meet at the notch, overlapping
            // along the pole side so their anti-aliased edges leave no seam
            pen.fill(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (5.0, 7.5)], color);
            pen.fill(&[(5.0, 6.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)], color);
            pen.closed(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)]);
        }
        FlagReject => {
            pen.line(&[(5.0, 17.0), (5.0, 3.5)]);
            pen.closed(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)]);
            pen.line(&[(8.0, 5.0), (12.0, 9.0)]);
            pen.line(&[(12.0, 5.0), (8.0, 9.0)]);
        }
        Gear => {
            pen.circle(10.0, 10.0, 2.5);
            for i in 0..8 {
                let a = (i as f32 * 45.0f32).to_radians();
                pen.line(&[(10.0 + 5.2 * a.cos(), 10.0 + 5.2 * a.sin()), (10.0 + 7.5 * a.cos(), 10.0 + 7.5 * a.sin())]);
            }
            pen.circle(10.0, 10.0, 5.2);
        }
        Filmstrip => {
            pen.rect(2.5, 5.0, 17.5, 15.0, 1.0);
            pen.rect_fill(5.0, 11.0, 8.5, 13.5, 0.3);
            pen.rect_fill(9.5, 11.0, 13.0, 13.5, 0.3);
            pen.line(&[(2.5, 9.5), (17.5, 9.5)]);
        }
        BeforeAfter => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.0);
            pen.line(&[(10.0, 2.5), (10.0, 17.5)]);
            pen.rect_fill(10.0, 4.0, 17.0, 16.0, 0.5);
        }
        ChevronDown => pen.line(&[(5.0, 7.5), (10.0, 12.5), (15.0, 7.5)]),
        Forward | ChevronRight => pen.line(&[(7.5, 5.0), (12.5, 10.0), (7.5, 15.0)]),
        Back | ChevronLeft => pen.line(&[(12.5, 5.0), (7.5, 10.0), (12.5, 15.0)]),
        ChevronDoubleLeft => {
            pen.line(&[(9.0, 5.0), (4.0, 10.0), (9.0, 15.0)]);
            pen.line(&[(16.0, 5.0), (11.0, 10.0), (16.0, 15.0)]);
        }
        ChevronDoubleRight => {
            pen.line(&[(4.0, 5.0), (9.0, 10.0), (4.0, 15.0)]);
            pen.line(&[(11.0, 5.0), (16.0, 10.0), (11.0, 15.0)]);
        }
        ChevronUp => pen.line(&[(5.0, 12.5), (10.0, 7.5), (15.0, 12.5)]),
        Plus => {
            pen.line(&[(10.0, 4.0), (10.0, 16.0)]);
            pen.line(&[(4.0, 10.0), (16.0, 10.0)]);
        }
        Minus => pen.line(&[(4.0, 10.0), (16.0, 10.0)]),
        Album => {
            pen.rect(3.0, 5.0, 15.0, 17.0, 1.0);
            pen.line(&[(6.0, 2.5), (17.5, 2.5), (17.5, 14.0)]);
        }
        Stack => {
            pen.rect(2.5, 7.0, 13.5, 17.5, 1.0);
            pen.line(&[(5.0, 4.5), (16.0, 4.5), (16.0, 14.5)]);
            pen.line(&[(7.5, 2.0), (18.5, 2.0), (18.5, 11.5)]);
        }
        SmartAlbum => {
            pen.rect(3.0, 5.0, 15.0, 17.0, 1.0);
            pen.line(&[(6.0, 2.5), (17.5, 2.5), (17.5, 14.0)]);
            // a small funnel: the album is a saved filter
            pen.closed(&[(5.5, 8.5), (12.5, 8.5), (10.0, 11.5), (10.0, 14.5), (8.0, 13.5), (8.0, 11.5)]);
        }
        Folder => pen.closed(&[(2.5, 5.0), (8.0, 5.0), (9.5, 7.0), (17.5, 7.0), (17.5, 15.5), (2.5, 15.5)]),
        Pencil => {
            pen.closed(&[(4.0, 16.0), (4.5, 12.5), (13.5, 3.5), (16.5, 6.5), (7.5, 15.5)]);
            pen.line(&[(11.5, 5.5), (14.5, 8.5)]);
        }
        Photos => {
            pen.rect(2.5, 4.0, 17.5, 16.0, 1.5);
            pen.line(&[(2.5, 13.5), (7.0, 9.5), (11.0, 13.0), (13.5, 11.0), (17.5, 14.5)]);
            pen.dot(13.5, 7.5, 1.3);
        }
        Clock => {
            pen.circle(10.0, 10.0, 7.0);
            pen.line(&[(10.0, 5.5), (10.0, 10.0), (13.5, 11.5)]);
        }
        Calendar => {
            // a page with a binding bar, two rings and a marked day
            pen.rect(3.0, 4.5, 17.0, 17.0, 1.5);
            pen.line(&[(3.0, 8.5), (17.0, 8.5)]);
            pen.line(&[(7.0, 2.5), (7.0, 6.0)]);
            pen.line(&[(13.0, 2.5), (13.0, 6.0)]);
            pen.rect(11.0, 11.5, 14.0, 14.5, 0.5);
        }
        Trash => {
            pen.line(&[(3.0, 5.5), (17.0, 5.5)]);
            pen.line(&[(8.0, 5.5), (8.0, 3.0), (12.0, 3.0), (12.0, 5.5)]);
            pen.closed(&[(5.0, 5.5), (15.0, 5.5), (14.0, 17.0), (6.0, 17.0)]);
        }
        Curve => {
            pen.rect(3.0, 3.0, 17.0, 17.0, 1.5);
            let pts: Vec<(f32, f32)> = (0..=12)
                .map(|i| {
                    let t = i as f32 / 12.0;
                    let y = t * t * (3.0 - 2.0 * t);
                    (4.5 + 11.0 * t, 15.5 - 11.0 * y)
                })
                .collect();
            pen.line(&pts);
        }
        ProfileGrid => {
            pen.rect_fill(3.5, 3.5, 9.0, 9.0, 0.5);
            pen.rect_fill(11.0, 3.5, 16.5, 9.0, 0.5);
            pen.rect_fill(3.5, 11.0, 9.0, 16.5, 0.5);
            pen.circle(14.0, 14.0, 2.5);
            pen.line(&[(15.8, 15.8), (17.5, 17.5)]);
        }
        Close => {
            pen.line(&[(5.0, 5.0), (15.0, 15.0)]);
            pen.line(&[(15.0, 5.0), (5.0, 15.0)]);
        }
        Check => pen.line(&[(4.0, 10.5), (8.5, 15.0), (16.0, 5.5)]),
        Brush => {
            pen.line(&[(16.5, 3.5), (9.0, 11.0)]);
            pen.closed(&[(9.0, 11.0), (6.0, 11.5), (4.0, 14.5), (3.5, 17.0), (6.0, 16.5), (8.5, 14.0)]);
        }
        Linear => {
            for (i, x) in [4.0, 7.5, 11.0, 14.5].iter().enumerate() {
                let a = 1.0 - i as f32 * 0.22;
                pen.p.line_segment([pen.pt(*x, 3.0), pen.pt(*x, 17.0)], Stroke::new(pen.s.width, color.gamma_multiply(a)));
            }
        }
        Radial => {
            pen.circle(10.0, 10.0, 7.0);
            pen.p.circle_stroke(pen.pt(10.0, 10.0), 3.5 * k, Stroke::new(pen.s.width, color.gamma_multiply(0.5)));
        }
        Sky => {
            pen.arc(8.0, 11.0, 3.2, 150.0, 300.0);
            pen.arc(12.0, 9.5, 3.8, 210.0, 360.0);
            pen.line(&[(5.0, 13.5), (15.5, 13.5)]);
            pen.line(&[(2.5, 17.0), (17.5, 17.0)]);
        }
        Subject => {
            pen.circle(10.0, 7.0, 3.0);
            pen.arc(10.0, 18.0, 6.5, 200.0, 340.0);
            pen.rect(2.5, 2.5, 17.5, 17.5, 2.0);
        }
        Play => pen.fill(&[(6.0, 4.0), (6.0, 16.0), (16.0, 10.0)], color),
        Pause => {
            pen.rect_fill(5.0, 4.0, 8.5, 16.0, 0.5);
            pen.rect_fill(11.5, 4.0, 15.0, 16.0, 0.5);
        }
        FaceBox => {
            pen.line(&[(2.5, 7.0), (2.5, 2.5), (7.0, 2.5)]);
            pen.line(&[(13.0, 2.5), (17.5, 2.5), (17.5, 7.0)]);
            pen.line(&[(2.5, 13.0), (2.5, 17.5), (7.0, 17.5)]);
            pen.line(&[(13.0, 17.5), (17.5, 17.5), (17.5, 13.0)]);
            pen.circle(10.0, 8.5, 2.4);
            pen.arc(10.0, 16.0, 4.5, 215.0, 325.0);
        }
        Picker => {
            // An eyedropper pointing down-left: a round bulb, a collar across the stem, a glass tube and its tip
            pen.dot(14.8, 5.2, 3.2);
            pen.line(&[(10.4, 5.2), (14.8, 9.6)]);
            pen.closed(&[(11.8, 6.6), (13.4, 8.2), (6.2, 15.4), (4.6, 13.8)]);
            pen.line(&[(5.4, 14.6), (3.0, 17.0)]);
        }
        Rotate => {
            pen.arc(10.0, 10.0, 6.5, 200.0, 470.0);
            pen.line(&[(3.0, 5.5), (4.0, 9.0), (7.5, 8.0)]);
        }
        RotateDrag => {
            // the upper arc of a circle, an arrowhead at each end pointing along it
            pen.arc(10.0, 14.0, 7.5, 200.0, 340.0);
            pen.line(&[(0.8, 9.6), (3.0, 11.9), (6.1, 11.0)]);
            pen.line(&[(19.2, 9.6), (17.0, 11.9), (13.9, 11.0)]);
        }
        Flip => {
            pen.line(&[(10.0, 2.5), (10.0, 17.5)]);
            pen.closed(&[(8.0, 5.0), (8.0, 15.0), (3.0, 15.0)]);
            pen.fill(&[(12.0, 5.0), (12.0, 15.0), (17.0, 15.0)], color);
        }
        Invert => {
            // as tall as the two-circle mask icons beside it
            pen.ring(10.0, 10.0, PAIR_R);
            pen.p.add(Shape::convex_polygon(
                (0..=16)
                    .map(|i| {
                        pen.pt(
                            10.0 + PAIR_R * ((90.0 + i as f32 * 180.0 / 16.0f32).to_radians()).cos(),
                            10.0 + PAIR_R * ((90.0 + i as f32 * 180.0 / 16.0f32).to_radians()).sin(),
                        )
                    })
                    .collect(),
                color,
                Stroke::NONE,
            ));
        }
        // The three two-circle icons share one pair of circles, sized so they fill as much of the grid as Invert's
        // disc. Filled parts reach the outer edge of the outlines (radius plus half the stroke), so a filled
        // circle looks as big as an outlined one.
        MaskAdd => {
            pen.disc(PAIR_L, 10.0, PAIR_R + 0.75);
            pen.disc(PAIR_R_X, 10.0, PAIR_R + 0.75);
        }
        MaskSubtract => {
            // The left disc less the right one: a strip of triangles between the left circle's outer arc and the right
            // circle's arc inside it, so no face colour has to be painted over the bite. A mesh has no smoothed edge,
            // so outlines are drawn over its edges.
            let theta = ((PAIR_R_X - PAIR_L) / 2.0 / PAIR_R).acos();
            let n = 32;
            let at = |cx: f32, from: f32, span: f32, i: usize| {
                let t = from + span * i as f32 / n as f32;
                pen.pt(cx + PAIR_R * t.cos(), 10.0 + PAIR_R * t.sin())
            };
            let mut mesh = egui::epaint::Mesh::default();
            for i in 0..=n {
                mesh.colored_vertex(at(PAIR_L, theta, std::f32::consts::TAU - 2.0 * theta, i), color);
                mesh.colored_vertex(at(PAIR_R_X, std::f32::consts::PI - theta, 2.0 * theta, i), color);
            }
            for i in 0..n as u32 {
                let q = 2 * i;
                mesh.add_triangle(q, q + 1, q + 2);
                mesh.add_triangle(q + 1, q + 2, q + 3);
            }
            pen.p.add(Shape::mesh(mesh));
            // the left circle's outline only outside the right one, so the empty circle has nothing drawn inside it
            let deg = theta.to_degrees();
            pen.arc(PAIR_L, 10.0, PAIR_R, deg, 360.0 - deg);
            pen.ring(PAIR_R_X, 10.0, PAIR_R);
        }
        MaskIntersect => {
            // The lens is convex: the left circle's arc inside the right one, then the right circle's inside the left.
            let theta = ((PAIR_R_X - PAIR_L) / 2.0 / PAIR_R).acos();
            let n = 12;
            let arc = |from: f32, cx: f32| -> Vec<Pos2> {
                (0..=n)
                    .map(|i| {
                        let a = from + 2.0 * theta * i as f32 / n as f32;
                        pen.pt(cx + PAIR_R * a.cos(), 10.0 + PAIR_R * a.sin())
                    })
                    .collect()
            };
            let mut lens = arc(-theta, PAIR_L);
            lens.extend(arc(std::f32::consts::PI - theta, PAIR_R_X));
            pen.p.add(Shape::convex_polygon(lens, color, Stroke::NONE));
            pen.ring(PAIR_L, 10.0, PAIR_R);
            pen.ring(PAIR_R_X, 10.0, PAIR_R);
        }
        Video => {
            pen.rect(2.5, 5.0, 13.0, 15.0, 1.5);
            pen.closed(&[(13.0, 8.5), (17.5, 6.0), (17.5, 14.0), (13.0, 11.5)]);
        }
        Heart => pen.closed(&[(10.0, 16.5), (3.5, 9.5), (4.0, 5.5), (7.5, 4.0), (10.0, 6.5), (12.5, 4.0), (16.0, 5.5), (16.5, 9.5)]),
        Edited => {
            pen.circle(10.0, 10.0, 7.0);
            pen.line(&[(7.0, 13.0), (13.0, 7.0)]);
        }
        Target => {
            pen.circle(10.0, 10.0, 6.0);
            pen.dot(10.0, 10.0, 2.0);
        }
        Chat => {
            // rounded bubble with a tail at the lower left
            pen.closed(&[
                (4.5, 3.5),
                (15.5, 3.5),
                (17.0, 5.0),
                (17.0, 12.0),
                (15.5, 13.5),
                (9.0, 13.5),
                (5.5, 16.8),
                (5.5, 13.5),
                (4.5, 13.5),
                (3.0, 12.0),
                (3.0, 5.0),
            ]);
            for x in [6.8, 10.0, 13.2] {
                pen.dot(x, 8.5, 1.1);
            }
        }
        RotateLeft => turn_arrow(&pen, false),
        RotateRight => turn_arrow(&pen, true),
        FlipHorizontal => {
            dashes(&pen, (10.0, 2.5), (10.0, 17.5));
            pen.closed(&[(8.0, 5.0), (8.0, 15.0), (3.0, 15.0)]);
            pen.closed(&[(12.0, 5.0), (12.0, 15.0), (17.0, 15.0)]);
        }
        FlipVertical => {
            dashes(&pen, (2.5, 10.0), (17.5, 10.0));
            pen.closed(&[(5.0, 8.0), (15.0, 8.0), (15.0, 3.0)]);
            pen.closed(&[(5.0, 12.0), (15.0, 12.0), (15.0, 17.0)]);
        }
        SwapAspect => {
            // a portrait frame and a landscape one, and a turn arrow over the landscape one
            pen.rect(3.0, 4.0, 8.5, 14.0, 1.0);
            pen.rect(9.5, 11.5, 17.0, 16.5, 1.0);
            pen.arc(13.0, 8.5, 3.5, 200.0, 340.0);
            pen.line(&[(17.5, 4.3), (16.4, 7.2), (13.7, 5.6)]);
        }
    }
}

/// A turn arrow: three quarters of a circle with an arrowhead on the end that points counter-clockwise; `right` mirrors
/// it across the vertical axis, so the two turns are mirror images.
fn turn_arrow(pen: &Pen<'_>, right: bool) {
    let m = |x: f32| if right { 20.0 - x } else { x };
    let (cx, cy, r) = (10.0_f32, 10.5_f32, 6.0_f32);
    let start = 205.0_f32.to_radians();
    let arc: Vec<(f32, f32)> = (0..=24)
        .map(|i| {
            let a = (205.0 + 265.0 * i as f32 / 24.0).to_radians();
            (m(cx + r * a.cos()), cy + r * a.sin())
        })
        .collect();
    pen.line(&arc);
    // the head sits on the arc's start, along the tangent that runs against the arc's own direction
    let tip = (cx + r * start.cos(), cy + r * start.sin());
    let along = (start.sin(), -start.cos());
    let across = (-along.1, along.0);
    let back = (tip.0 - along.0 * 3.4, tip.1 - along.1 * 3.4);
    let barb = |side: f32| (m(back.0 + across.0 * side * 2.8), back.1 + across.1 * side * 2.8);
    pen.line(&[barb(1.0), (m(tip.0), tip.1), barb(-1.0)]);
}

/// A dashed straight line from `a` to `b` on the 20×20 grid.
fn dashes(pen: &Pen<'_>, a: (f32, f32), b: (f32, f32)) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy);
    let (dash, gap) = (2.0_f32, 1.5_f32);
    let mut at = 0.0_f32;
    while at < len {
        let end = (at + dash).min(len);
        pen.line(&[(a.0 + dx * at / len, a.1 + dy * at / len), (a.0 + dx * end / len, a.1 + dy * end / len)]);
        at += dash + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_arrowheads_have_both_halves() {
        for icon in [Icon::Back, Icon::Forward] {
            for scale in [1.0, 2.0] {
                let mut view = crate::headless::HeadlessView::new();
                let raw = crate::headless::HeadlessView::raw_input(vec2(64.0, 64.0), scale, 0.0, vec![]);
                view.run(raw, |ui| {
                    ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
                    paint(ui.painter(), Rect::from_center_size(pos2(32.0, 32.0), vec2(18.6, 18.6)), icon, Color32::WHITE);
                });
                let image = view.paint(&Default::default());
                let middle = image.pixels.len() / 2;
                let upper: u64 = image.pixels[..middle].iter().map(|p| u64::from(p.r())).sum();
                let lower: u64 = image.pixels[middle..].iter().map(|p| u64::from(p.r())).sum();
                assert!(upper > 0 && lower > 0, "the arrow must render");
                assert!(upper.abs_diff(lower) < upper / 20, "arrowhead must be symmetric at scale {scale}: {upper} above, {lower} below");
            }
        }
    }

    #[test]
    fn wand_has_its_stick_and_its_sparkles() {
        let mut view = crate::headless::HeadlessView::new();
        let raw = crate::headless::HeadlessView::raw_input(vec2(40.0, 40.0), 1.0, 0.0, vec![]);
        view.run(raw, |ui| {
            ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
            paint(ui.painter(), Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 40.0)), Icon::Wand, Color32::WHITE);
        });
        let image = view.paint(&Default::default());
        let w = image.size[0];
        let lit = |x0: usize, y0: usize, x1: usize, y1: usize| -> u64 {
            (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| u64::from(image.pixels[y * w + x].r())).sum()
        };
        // the stick runs through the bottom left quarter, the large sparkle sits in the top right
        assert!(lit(4, 22, 18, 36) > 0, "the stick must render");
        assert!(lit(22, 4, 36, 18) > 0, "the sparkle must render");
    }

    /// The targeted-adjustment glyph is a ring with a dot, centred in its box. It used to carry a
    /// pair of up/down arrows pushed against the ring, which at the Tone Curve button's size read as
    /// one blob and left the ring off-centre. Along the middle row there are three marks: the ring's
    /// two sides with the dot between them, centred on the icon, and nothing is lit outside the
    /// ring's box.
    #[test]
    fn targeted_adjustment_is_a_ring_with_a_dot_centred_in_its_box() {
        let mut view = crate::headless::HeadlessView::new();
        let raw = crate::headless::HeadlessView::raw_input(vec2(64.0, 64.0), 2.0, 0.0, vec![]);
        view.run(raw, |ui| {
            ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
            paint(ui.painter(), Rect::from_center_size(pos2(32.0, 32.0), vec2(16.0, 16.0)), Icon::Target, Color32::WHITE);
        });
        let image = view.paint(&Default::default());
        let (width, height) = (image.size[0], image.size[1]);
        let lit_at = |x: usize, y: usize| image.pixels.get(y * width + x).is_some_and(|p| p.r() > 96);
        // the two pixel rows either side of the glyph's centre line
        let lit: Vec<bool> = (0..width).map(|x| (63..=64).any(|y| lit_at(x, y))).collect();
        let mut marks: Vec<(usize, usize)> = Vec::new();
        for (x, on) in lit.iter().enumerate() {
            match (*on, marks.last_mut()) {
                (true, Some(m)) if m.1 + 1 == x => m.1 = x,
                (true, _) => marks.push((x, x)),
                _ => {}
            }
        }
        assert_eq!(marks.len(), 3, "ring (2 sides) and dot, nothing else: {marks:?}");
        // the icon's centre is the pixel boundary between columns 63 and 64
        let (left, right) = (marks[0].0, marks[2].1);
        assert!((left + right).abs_diff(127) <= 1, "centred on the icon: the ring spans {left}..={right}");
        // the dot is between the ring's sides, centred too
        let dot = marks[1];
        assert!((dot.0 + dot.1).abs_diff(127) <= 1, "the dot is centred: it spans columns {}..={}", dot.0, dot.1);
        // the ring's top and bottom, read on the two columns either side of the centre line
        let rows: Vec<usize> = (0..height).filter(|&y| (63..=64).any(|x| lit_at(x, y))).collect();
        let (top, bottom) = (rows.first().copied().unwrap_or(0), rows.last().copied().unwrap_or(0));
        assert!((top + bottom).abs_diff(127) <= 1, "centred on the icon: the ring spans rows {top}..={bottom}");
        // and nothing else is lit outside the ring's box: no arrow above, below or beside it
        let stray: Vec<(usize, usize)> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| lit_at(x, y) && !((left..=right).contains(&x) && (top..=bottom).contains(&y)))
            .collect();
        assert!(stray.is_empty(), "lit pixels outside the ring: {stray:?}");
    }
}
