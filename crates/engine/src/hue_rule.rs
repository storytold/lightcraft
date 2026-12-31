//! Hue rules: a set distance between the hues of the Shadows, Midtones and Highlights wheels of Color Grading.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ColorGrading, Wheel};

use crate::Session;

/// Where the wheels' hues lie from each other while they are linked. The Global wheel is never linked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HueRule {
    Same,
    Analogous,
    Complementary,
    SplitComplementary,
    Triad,
}

impl HueRule {
    /// Every rule with its id in commands.
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::Same, "same"),
        (Self::Analogous, "analogous"),
        (Self::Complementary, "complementary"),
        (Self::SplitComplementary, "splitComplementary"),
        (Self::Triad, "triad"),
    ];

    pub fn id(self) -> &'static str {
        Self::ALL.iter().find(|(rule, _)| *rule == self).map_or("", |(_, id)| id)
    }

    /// How far (degrees) Shadows, Midtones and Highlights lie from the rule's base hue.
    fn offsets(self) -> [f64; 3] {
        match self {
            Self::Same => [0.0, 0.0, 0.0],
            Self::Analogous => [330.0, 0.0, 30.0],
            Self::Complementary => [180.0, 0.0, 0.0],
            Self::SplitComplementary => [150.0, 0.0, 210.0],
            Self::Triad => [240.0, 0.0, 120.0],
        }
    }

    /// The base hues that the wheels of `g` stand for. All alike when the rule fits.
    fn bases(self, g: &ColorGrading) -> [f64; 3] {
        let [s, m, h] = self.offsets();
        let base = |wheel: Wheel, offset: f64| (if wheel.hue.is_finite() { wheel.hue } else { 0.0 }) - offset;
        [base(g.shadows, s), base(g.midtones, m), base(g.highlights, h)]
    }

    /// Whether the hues of `g` are where the rule puts them, to within a degree.
    pub(crate) fn fits(self, g: &ColorGrading) -> bool {
        let [s, m, h] = self.bases(g);
        [m, h].into_iter().all(|base| {
            let apart = (base - s).rem_euclid(360.0);
            apart.min(360.0 - apart) < 1.0
        })
    }

    /// Turn the other wheels to where the rule puts them from the hue of the wheel `kept`.
    pub(crate) fn turn(self, g: &mut ColorGrading, kept: LinkedWheel) {
        let [s, m, h] = self.bases(g);
        let base = match kept {
            LinkedWheel::Shadows => s,
            LinkedWheel::Midtones => m,
            LinkedWheel::Highlights => h,
        };
        let to = self.offsets().map(|offset| (base + offset).rem_euclid(360.0));
        for ((wheel, name), hue) in wheels_mut(g).into_iter().zip(LinkedWheel::ALL).zip(to) {
            if name != kept {
                wheel.hue = hue;
            }
        }
    }

    /// After an edit that took the wheels from `before` to `after`: when it changed the hue of one wheel, the others
    /// turn with it. An edit that changed more of them stays as it is, and one that names more than one is not for this
    /// function at all ([`LinkedWheel::several_hues`]). `color`: whether the edit set a wheel's saturation too, so that
    /// 0 means "no color" and its hue, which then says nothing, stays where the rule has it.
    pub(crate) fn follow(self, before: &ColorGrading, after: &mut ColorGrading, color: impl Fn(LinkedWheel) -> bool) {
        let mut turned = None;
        for ((name, old), new) in LinkedWheel::ALL.into_iter().zip(wheels(before)).zip(wheels(after)) {
            if old.hue != new.hue {
                if turned.is_some() {
                    return;
                }
                turned = Some((name, old.hue, new.sat));
            }
        }
        match turned {
            Some((name, hue, sat)) if sat == 0.0 && color(name) => {
                for (wheel, _) in wheels_mut(after).into_iter().zip(LinkedWheel::ALL).filter(|(_, other)| *other == name) {
                    wheel.hue = hue;
                }
            }
            Some((name, ..)) => self.turn(after, name),
            None => {}
        }
    }
}

/// A wheel whose hue a [`HueRule`] links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkedWheel {
    Shadows,
    Midtones,
    Highlights,
}

impl LinkedWheel {
    /// In the order of [`HueRule::offsets`].
    const ALL: [Self; 3] = [Self::Shadows, Self::Midtones, Self::Highlights];

    /// Whether an edit names the hues of more than one wheel (`named`: whether it sets a control). All of them are then
    /// as it gives them, also one that was there already, so no wheel turns.
    pub(crate) fn several_hues(named: impl Fn(&str) -> bool) -> bool {
        ["grading.shadows.hue", "grading.midtones.hue", "grading.highlights.hue"].into_iter().filter(|control| named(control)).count() > 1
    }

    /// The control of its saturation.
    pub(crate) fn sat_control(self) -> &'static str {
        match self {
            Self::Shadows => "grading.shadows.sat",
            Self::Midtones => "grading.midtones.sat",
            Self::Highlights => "grading.highlights.sat",
        }
    }

    /// The wheel whose hue stays when a rule is chosen without naming one: the most saturated, Midtones when none is.
    pub(crate) fn strongest(g: &ColorGrading) -> Self {
        if g.highlights.sat > g.midtones.sat && g.highlights.sat >= g.shadows.sat {
            Self::Highlights
        } else if g.shadows.sat > g.midtones.sat {
            Self::Shadows
        } else {
            Self::Midtones
        }
    }
}

fn wheels(g: &ColorGrading) -> [Wheel; 3] {
    [g.shadows, g.midtones, g.highlights]
}

fn wheels_mut(g: &mut ColorGrading) -> [&mut Wheel; 3] {
    [&mut g.shadows, &mut g.midtones, &mut g.highlights]
}

impl Session {
    /// The rule that links the hues of photo `id`'s wheels. A chosen rule counts only while the hues are where it puts
    /// them: after an undo, a preset or a paste that moved them it is off, so the next turn of a wheel doesn't make
    /// the others jump. Kept until the library closes, not with the photo. A drag keeps to what held when it began, until
    /// an edit in it moves the hues off the rule: a wheel dragged past the hue where the rule fits again leaves the others
    /// alone.
    pub fn hue_rule(&self, id: PhotoId) -> Option<HueRule> {
        let rule = match self.interaction.as_ref().filter(|i| i.photo == id) {
            Some(interaction) => interaction.hue_rule?,
            None => *self.hue_rules.get(&id)?,
        };
        rule.fits(&self.develop_of(id)?.grading).then_some(rule)
    }
}
