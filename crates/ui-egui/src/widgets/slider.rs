//! LightCraft's develop slider row on the framework's `SliderField`: the caption and the typed value on one line
//! over the track, as in Lightroom. The framework owns the gestures: a drag or click on the track, Shift for a
//! fine drag, a click on the value to type one (Return applies, Escape restores), a drag on the value or the
//! caption to scrub it, a double-click on the caption or the thumb to reset, the vertical arrows of a hovered or
//! focused row (Shift: five nudges), sideways and armed wheel nudges, and AccessKit increment and decrement.
//! This module keeps LightCraft's own words: the control's steps and nudges, its typed-value grammar
//! ([`super::typed_value`]), the Kelvin temperature track, the coloured tracks and the automation names
//! (`slider:`, `sliderValue:`, `sliderField:`, `sliderLabel:`, `sliderThumb:`).

use craft::behavior::press::MAX_CLICK_TIME;
use craft::behavior::{Buttons, EditEvent, EditEvents, Mixed, NumberCodec, PointerButton, PointerEvent, PressStart, Proposal, Reader};
use craft::ui::contract::{Bind, MemoProps, MemoView, Outbox, Props as _, Show as _, Sizing};
use craft::ui::form::{FieldDecimals, SliderField};
use craft::ui::runtime::env::{WheelScope, with_env};
use craft::ui::runtime::keys::{ScalarKeyPolicy, ScalarKeyTrigger};
use craft::ui::runtime::pointer;
use craft::ui::value_drag::{DragModifier, DragModifiers, SliderFill, SliderScale, TrackFace};
use egui::{Rect, Ui};
use lightcraft_develop::{ControlSpec, KelvinScale, Track};

/// What a slider did this pass, as one summary of the framework's edit stream.
#[derive(Default, Debug, Clone, Copy)]
pub struct SliderOut {
    /// The value to show and store now: a drag's or scrub's live value, a typed or stepped one, or the value an
    /// abandoned drag restores.
    pub value: Option<f64>,
    /// A gesture began: an undo step opens (a whole change in one go both begins and stops).
    pub drag_started: bool,
    /// The gesture ended with its value: the undo step closes.
    pub drag_stopped: bool,
    /// The gesture was abandoned (Escape during a drag, the row going away): what it changed goes back.
    pub cancelled: bool,
}

/// The crop angle: the one control whose value reads `+1.40°` (a sign, two decimals, the degree sign) and that is also
/// registered as `cropAngleField`. Everything that makes its row look or behave differently is keyed on this id, which
/// the row's memo key already holds (`spec_key`).
const CROP_ANGLE: &str = "crop.angle";

/// How far a scrub of the crop angle's value or caption moves it per point, in degrees.
const ANGLE_SCRUB: f64 = 0.05;

/// The instruction a slider's value gives on hover and to screen readers.
pub(crate) const VALUE_HINT: &str = "Click to type a value, drag to change it";

/// One slider row: its control, the value shown, and what tells its state apart.
pub(crate) struct Row<'a> {
    pub spec: &'a ControlSpec,
    pub value: f64,
    pub enabled: bool,
    /// A caption in place of the control's own label ("Straighten" for the crop angle).
    pub label: Option<&'a str>,
    /// Keeps a typed draft or a gesture with what it edits (the photo): a new owner starts afresh.
    pub salt: egui::Id,
    /// The key the row's parts are recorded under (`inspect::recorded`), for a panel whose callers read them;
    /// by default one derived from the row's id.
    pub record: Option<egui::Id>,
}

/// What [`field`] showed. The events are the pass's own: a pass that replays a settled row has none.
pub(crate) struct Shown {
    pub events: EditEvents<f64>,
    /// The track's component id, for adapters that route keys to a row themselves.
    pub track: Option<egui::Id>,
}

/// A slider row on a develop control: `slider:{id}` etc. name its parts for automation.
pub fn slider(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label_override: Option<&str>) -> SliderOut {
    slider_salted(ui, spec, value, enabled, label_override, egui::Id::NULL)
}

/// [`slider`] with an already translated spoken name, distinct from the short painted caption.
/// HSL's All view repeats each colour under three group headings.
pub fn slider_named(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label: Option<&str>, spoken: Option<&str>) -> SliderOut {
    let row = Row { spec, value, enabled, label, salt: egui::Id::NULL, record: None };
    let shown = field_named(ui, &row, spoken);
    if !real(ui) {
        return SliderOut::default();
    }
    summarize(&shown.events, value)
}

/// [`slider_salted`] that paints `short` and is heard by its control's own label: the Channel Mixer draws "Red",
/// "Green" and "Blue" under each output's sub-title, and a screen reader hears "Blue from Red" (issue #2158).
pub(crate) fn slider_short(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, short: &str, salt: egui::Id) -> SliderOut {
    let spoken = crate::i18n::tr(spec.label).to_owned();
    let row = Row { spec, value, enabled, label: Some(short), salt, record: None };
    let shown = field_named(ui, &row, Some(&spoken));
    if !real(ui) {
        return SliderOut::default();
    }
    summarize(&shown.events, value)
}

/// [`slider_salted`] with the Kelvin temperature's track on `kelvin` (Settings ▸ Interface ▸ Temp slider scale);
/// every other control's track is linear whatever it is.
pub(crate) fn slider_on(
    ui: &mut Ui,
    spec: &ControlSpec,
    value: f64,
    enabled: bool,
    label: Option<&str>,
    salt: egui::Id,
    kelvin: KelvinScale,
) -> SliderOut {
    let row = Row { spec, value, enabled, label, salt, record: None };
    let shown = field_on(ui, &row, None, kelvin);
    if !real(ui) {
        return SliderOut::default();
    }
    summarize(&shown.events, value)
}

/// [`slider`], its state kept apart per `salt` (the photo it edits).
pub(crate) fn slider_salted(ui: &mut Ui, spec: &ControlSpec, value: f64, enabled: bool, label: Option<&str>, salt: egui::Id) -> SliderOut {
    slider_row(ui, &Row { spec, value, enabled, label, salt, record: None })
}

/// [`slider`] for a full [`Row`].
pub(crate) fn slider_row(ui: &mut Ui, row: &Row<'_>) -> SliderOut {
    let shown = field(ui, row);
    if !real(ui) {
        return SliderOut::default();
    }
    summarize(&shown.events, row.value)
}

/// Whether this pass acts: never a sizing pass or the framework's measuring pass.
fn real(ui: &Ui) -> bool {
    !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx())
}

/// The pass's edit events as a [`SliderOut`]. A `Set` (a key, a typed value, a reset, a click on the track) is a
/// whole change: it begins and stops at once, so it is one undo step.
pub(crate) fn summarize(events: &EditEvents<f64>, current: f64) -> SliderOut {
    let mut out = SliderOut::default();
    let mut shown = current;
    let mut land = |out: &mut SliderOut, value: f64| {
        if value.is_finite() && (value - shown).abs() > 1e-12 {
            out.value = Some(value);
            shown = value;
        }
    };
    for event in events {
        match event {
            EditEvent::Begin { .. } => out.drag_started = true,
            EditEvent::Update { value, .. } => land(&mut out, *value),
            EditEvent::Commit { after, .. } => {
                land(&mut out, *after);
                out.drag_stopped = true;
            }
            EditEvent::Set { after, .. } => {
                land(&mut out, *after);
                out.drag_started = true;
                out.drag_stopped = true;
            }
            EditEvent::Cancel { before, .. } => {
                if let Some(Mixed::Same(before)) = before {
                    land(&mut out, *before);
                }
                out.cancelled = true;
            }
            _ => {}
        }
    }
    out
}

/// The framework row for `row`, with LightCraft's steps, grammar, track and automation names.
pub(crate) fn field(ui: &mut Ui, row: &Row<'_>) -> Shown {
    field_named(ui, row, None)
}

/// Everything the row's framework field reads, so the framework can tell a settled row from a changed one.
#[derive(MemoProps)]
struct RowProps<'a> {
    #[memo_props(covered_by = "spec_key", reason = "the key holds every field of the spec the row reads")]
    spec: ControlSpec,
    spec_key: (&'static str, f64, f64, f64, f64, u8, String),
    value: f64,
    enabled: bool,
    name: String,
    id: egui::Id,
    scrub_rate: f64,
    #[memo_props(hash = "a plain enum of the Temp slider scale choices; its Hash tells the scales apart")]
    kelvin: KelvinScale,
    events: Outbox<'a, EditEvents<f64>>,
}

/// Whether a row is in use, from its last real pass: its area, and whether the focus or its field's menu is in it.
#[derive(Clone, Copy)]
struct Engaged {
    rect: Rect,
    held: bool,
}

#[cfg(test)]
thread_local! {
    /// How many times a row's field was built, for the test that a settled row is not.
    pub(super) static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn field_named(ui: &mut Ui, row: &Row<'_>, spoken: Option<&str>) -> Shown {
    field_on(ui, row, spoken, KelvinScale::default())
}

/// [`field_named`] with the Kelvin temperature's track on `kelvin`.
pub(crate) fn field_on(ui: &mut Ui, row: &Row<'_>, spoken: Option<&str>, kelvin: KelvinScale) -> Shown {
    let spec = row.spec;
    let name = crate::i18n::tr(row.label.unwrap_or(spec.label)).to_owned();
    let id = ui.scope_id().with(("lc-slider", spec.id, row.salt));
    // A scrub of the value moves it as far as the same drag on the thumb where the press starts: the track's slope
    // at the value over the track's value span (as the last pass laid it out; before that, the row's width less its
    // margins and a thumb). Keep the rate through release, which uses it again to apply the last pointer position.
    // A rate recomputed after a pointer move would feed back on itself on a non-linear track.
    let rate_key = id.with("scrub-rate");
    let continuing = pointer::press_state(ui.ctx()).press.is_none() && pointer::press_running(ui.ctx());
    let held = continuing.then(|| ui.data(|data| data.get_temp::<f64>(rate_key))).flatten();
    let scrub_rate = held.unwrap_or_else(|| {
        if spec.id == CROP_ANGLE {
            return ANGLE_SCRUB;
        }
        let span = ui.data(|data| data.get_temp::<f32>(id.with("span"))).unwrap_or(ui.available_width() - 46.0 - 14.0).max(1.0);
        track_slope(spec, row.value, kelvin) / f64::from(span)
    });
    ui.data_mut(|data| data.insert_temp(rate_key, scrub_rate));
    let mut sent = Vec::new();
    let props = RowProps {
        spec: *spec,
        spec_key: (spec.id, spec.min, spec.max, spec.default, spec.step, spec.decimals, format!("{:?}", spec.track)),
        value: row.value,
        enabled: row.enabled,
        name: name.clone(),
        id,
        scrub_rate,
        kelvin,
        events: Outbox::new(&mut sent),
    };
    // The record stays outside the view: a replay adds the settled row's parts to it, so every pass still names them.
    // A row in use runs as a plain view: the framework keys a memoized view by none of its field's own menu, typed
    // draft or gesture state, so a replay could keep showing the row as it was before a right click.
    let engaged =
        ui.data(|data| data.get_temp::<Engaged>(id.with("engaged"))).is_some_and(|engaged| engaged.held || ui.rect_contains_pointer(engaged.rect));
    let (_, record) = craft::ui::runtime::inspect::record(ui, row.record.unwrap_or_else(|| id.with("record")), |ui| {
        if engaged {
            let mut props = props;
            show_row(&mut props, ui);
        } else {
            let _ = MemoView::new(id, props, show_row).show(ui);
        }
    });
    let mut events = sent.pop().unwrap_or_default();
    let mut track = None;
    let mut value_id = None;
    if let Some(record) = record {
        (track, value_id) = publish(ui, row, id, spoken.unwrap_or(&name), &events, &record);
    }
    if row.enabled {
        super::slider_wheel::consume_claim(ui, track.into_iter().chain(value_id));
    }
    if real(ui)
        && let Some(value_id) = value_id
    {
        // The edit lands after the pass that pushed it, so the new value shows up in a later pass: that one speaks it.
        let announce_key = id.with("lc-value-announce");
        let marker = ui.ctx().data(|data| data.get_temp::<Announce>(announce_key));
        if let Some(marker) = marker {
            let frame = ui.ctx().cumulative_frame_nr();
            if marker.announced.is_some_and(|announced| frame > announced) {
                // The frame that spoke it completed, so it was seen; a discarded pass and its retry share a frame.
                ui.ctx().data_mut(|data| data.remove::<Announce>(announce_key));
            } else if row.value != marker.before {
                // Kept until that frame completes: a discarded pass rebuilds the tree in its retry, which needs the flag too.
                ui.ctx().accesskit_node_builder(value_id, |node| node.set_live(egui::accesskit::Live::Polite));
                let marker = Announce { announced: Some(frame), ..marker };
                ui.ctx().data_mut(|data| data.insert_temp(announce_key, marker));
            } else if ui.ctx().cumulative_pass_nr() > marker.pass.saturating_add(2) {
                ui.ctx().data_mut(|data| data.remove::<Announce>(announce_key));
            }
        }
        if let Some(steps) = take_value_nudge(ui.ctx(), spec.id)
            && row.enabled
            && ui.is_enabled()
        {
            let after = super::nudged(spec, row.value, f64::from(steps));
            if after != row.value {
                events.push(EditEvent::set(Mixed::Same(row.value), after, spec.label.into(), None));
                let marker = Announce { before: row.value, pass: ui.ctx().cumulative_pass_nr(), announced: None };
                ui.ctx().data_mut(|data| data.insert_temp(announce_key, marker));
            }
        }
    }
    Shown { events, track }
}

/// The framework row for `props`, with LightCraft's steps, grammar, track and automation names.
fn show_row(props: &mut RowProps<'_>, ui: &mut Ui) {
    #[cfg(test)]
    BUILDS.with(|builds| builds.set(builds.get() + 1));
    let spec = &props.spec;
    let number_spec = props.spec;
    let nudge = super::nudge_unit(spec);
    // Lightroom's keys: a nudge is about 1/200 of the range on the control's steps, Shift five, on the hovered or
    // the focused row; a wheel notch is a nudge too.
    let policy = ScalarKeyPolicy::new(nudge).model_step(spec.step).shift_factor(5.0).trigger(ScalarKeyTrigger::HoveredOrFocused);
    let (id, enabled, value, scrub_rate, kelvin) = (props.id, props.enabled, props.value, props.scrub_rate, props.kelvin);
    let name = props.name.clone();
    // A vertical wheel edits only a row a press selected; a sideways swipe edits the row under the pointer.
    let out = with_env(
        ui,
        |set| {
            set.wheel = Some(WheelScope::Directional);
            // Lightroom's dense rows: the caption line and the track at the small control size
            set.size = Some(craft::theme::ControlSize::Sm);
        },
        |ui| {
            egui::Frame::NONE
                .inner_margin(super::panel_margin(0.0, 0.0))
                .show(ui, |ui| {
                    let face = (enabled && ui.is_enabled()).then(|| track_face(&spec.track)).flatten();
                    let angle = spec.id == CROP_ANGLE;
                    // the product's whole-value grammar: +12 is absolute, either decimal separator, K or %; an angle may
                    // also carry its degree sign
                    let mut codec = NumberCodec::new(Reader::new(), usize::from(spec.decimals))
                        .parse_with(move |text| super::typed_value(&number_spec, if angle { text.trim().trim_end_matches('°') } else { text }));
                    if angle {
                        // a turned angle is written as the readout writes it: a sign, every decimal
                        codec = codec.fixed().explicit_plus();
                    }
                    let mut field = SliderField::new(name.clone(), Bind::given(value).reset(spec.default), spec.min..=spec.max)
                        .id(id)
                        .step(spec.step)
                        .wheel_step(nudge)
                        .key_policy(policy)
                        .pointer_model_step(spec.step)
                        .scrub_step(scrub_rate)
                        // Shift drags a tenth as far, as Lightroom's sliders do
                        .pointer_modifiers(DragModifiers::new(Some(DragModifier::Shift), None))
                        .number_codec(codec)
                        .scale(if spec.id == "wb.temp" { kelvin_scale(kelvin) } else { SliderScale::Linear })
                        .fill(SliderFill::None)
                        .tooltip(crate::i18n::tr(VALUE_HINT).to_owned())
                        .enabled(enabled)
                        .sizing(Sizing::FillWidth);
                    if angle {
                        // `+1.40°`: a sign on a turned angle, two decimals always, then the degree sign
                        field = field.field_decimals(FieldDecimals::Fixed(2)).explicit_plus().unit("°".to_owned());
                    }
                    if let Some(face) = face {
                        field = field.track_face(face);
                    }
                    // The row takes the room it measures at the panel's width and is shown there. Measured in the
                    // flow of the run it is in, so the body's measuring run and its real run record and check the same
                    // leaf (a measure wrapped in a measuring run of its own was a leaf the real run never asked).
                    let width = ui.available_width().max(1.0);
                    let size = field.measure_in(ui, Proposal::Width(width));
                    let (_, room) = ui.allocate_space(egui::vec2(width, size.y));
                    field.show_at(ui, room)
                })
                .inner
        },
    );
    // Kept for a pass that replays the row: its parts that have no egui response of their own borrow this one's layer.
    // Only the layer is kept: a stored `Response` holds its `Context`, which would then hold it in its own memory.
    ui.ctx().data_mut(|data| data.insert_temp(id.with("layer"), out.response.layer_id));
    props.events.send(out.edit.events);
}

/// A nudge's edit that has been pushed but not yet seen in the row: the value before it, the pass that pushed it, and
/// the frame that spoke the new value (set once the row shows it). The marker stays until that frame completes, so a
/// discarded pass and its retry, which share a frame, both carry the live flag.
#[derive(Clone, Copy)]
struct Announce {
    before: f64,
    pass: u64,
    announced: Option<u64>,
}

/// A pointer-over-the-value nudge waiting for the pass that draws its row: the control's name (the same on every
/// photo, unlike the readout's id) and the steps (Shift is five) the arrow presses of one input batch add up to.
#[derive(Clone)]
struct ValueNudge {
    control: String,
    steps: i32,
}

fn value_nudge_key() -> egui::Id {
    egui::Id::unique("lc-hover-value-nudge")
}

/// The name a control shares its hover target with: white balance has a raw row and a rendered-photo row, and a nudge
/// queued over one belongs to the other after the photo changes.
fn hover_target(control: &str) -> &str {
    match control {
        "wb.tempRel" => "wb.temp",
        "wb.tintRel" => "wb.tint",
        other => other,
    }
}

fn same_target(a: &str, b: &str) -> bool {
    hover_target(a) == hover_target(b)
}

/// Queues `steps` for the control named `control`; later calls in the same batch add up.
pub(crate) fn queue_value_nudge(ctx: &egui::Context, control: &str, steps: i32) {
    ctx.data_mut(|data| {
        let key = value_nudge_key();
        let steps = match data.get_temp::<ValueNudge>(key) {
            Some(old) if same_target(&old.control, control) => old.steps.saturating_add(steps),
            _ => steps,
        };
        data.insert_temp(key, ValueNudge { control: control.to_owned(), steps });
    });
}

/// Forgets a waiting nudge.
pub(crate) fn drop_value_nudge(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<ValueNudge>(value_nudge_key()));
}

/// Whether a nudge is waiting to be applied.
pub(crate) fn value_nudge_pending(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<ValueNudge>(value_nudge_key()).is_some())
}

/// Takes the waiting nudge when it is for the control named `control`.
fn take_value_nudge(ctx: &egui::Context, control: &str) -> Option<i32> {
    ctx.data_mut(|data| {
        let key = value_nudge_key();
        let pending = data.get_temp::<ValueNudge>(key).filter(|pending| same_target(&pending.control, control))?;
        data.remove::<ValueNudge>(key);
        Some(pending.steps)
    })
}

/// Names the row's real parts for automation, says how to reset it, keeps the shortcut gate's slider focus and
/// gives the value field back after a typed edit ends. Returns the track's id and the value readout's.
fn publish(
    ui: &Ui,
    row: &Row<'_>,
    id: egui::Id,
    name: &str,
    events: &EditEvents<f64>,
    record: &craft::ui::runtime::inspect::Recorded,
) -> (Option<egui::Id>, Option<egui::Id>) {
    let spec = row.spec;
    let ctx = ui.ctx();
    let focused = craft::ui::runtime::focus::focused_rec(ctx);
    let reset_hint = crate::i18n::tr_format!("{name} — double-click to reset it", name = name);
    let mut track = None;
    let mut value = None;
    let mut number_focus = None;
    let mut reopen_value = None;
    let mut engaged = Engaged { rect: Rect::NOTHING, held: false };
    let ended = events.iter().any(|event| matches!(event, EditEvent::Set { .. } | EditEvent::Commit { .. } | EditEvent::Cancel { .. }));
    // Return or Escape gives the keyboard back too, as LightCraft's fields did (and the dialogs' number fields do):
    // the field has applied its commit or put its text back first, so nothing is lost.
    // (The framework's key stage takes the keys from egui's events; it still says which keys are down.)
    let keyed = key_went_down(ctx, "Enter", egui::Id::unique(("lc-slider-enter-down", spec.id)).with(row.salt))
        | key_went_down(ctx, "Escape", egui::Id::unique(("lc-slider-escape-down", spec.id)).with(row.salt))
        // An Escape pressed and let go within one input batch (a quick tap, automation) is never among the keys down;
        // the key stage still says the pass had an Escape that cancelled.
        | craft::ui::runtime::keys::escape_mods(ctx).is_some();
    // On the opening release's pass the key arrives before the field has the focus: it gives the keyboard back on
    // the next pass, once the focus has landed.
    let pending_key = egui::Id::unique(("lc-slider-blur-pending", spec.id)).with(row.salt);
    let pending = ctx.data_mut(|data| data.remove_temp::<bool>(pending_key)).unwrap_or(false);
    let giving_back = ended || keyed || pending;
    for (index, element) in record.elements.iter().enumerate() {
        engaged.rect = engaged.rect.union(element.rect);
        engaged.held |= element.component == "PopupBody" || focused.as_ref().is_some_and(|focused| focused.stop.id == element.id);
        let Some(facts) = &element.facts else { continue };
        // The field's text menu is recorded inside this row's overlay. Its real row takes the press; this only
        // keeps the product's locator.
        if element.component == "MenuItem" {
            let paste = craft::ui::runtime::commands::resolve(ctx, craft::ui::runtime::commands::EditCommands::Paste);
            if element.part.is_none()
                && facts.name.as_deref() == Some(paste.label.as_ref())
                && let Some(response) = ctx.read_response(element.id)
            {
                super::register_response(format!("sliderField:{}:paste", spec.id), element.rect, &response);
            }
            continue;
        }
        let prefix = match facts.role.as_str() {
            "Slider" => "slider",
            "SpinButton" => "sliderValue",
            "Label" => "sliderLabel",
            _ => continue,
        };
        let rect = record.stop_rect(index).unwrap_or(element.rect);
        // The recorded element is the actual framework owner, also for an arena child with no egui response of its
        // own: the alias names it, it is no second widget.
        let hit = match ctx.read_response(element.id) {
            Some(response) => {
                super::WidgetHit { id: response.id, layer_id: response.layer_id, interact_rect: response.interact_rect, enabled: response.enabled() }
            }
            None => {
                let Some(layer_id) = ctx.data(|data| data.get_temp::<egui::LayerId>(id.with("layer"))) else { continue };
                super::WidgetHit { id: element.id, layer_id, interact_rect: rect.intersect(ui.clip_rect()), enabled: row.enabled && ui.is_enabled() }
            }
        };
        let focus = focused.as_ref().filter(|focused| focused.stop.id == element.id);
        let mut target = rect;
        match prefix {
            "slider" => {
                track = Some(element.id);
                // Keep the framework slider and all its semantics; only qualify its spoken name.
                super::screen_reader_name(ctx, element.id, name);
                let thumb = record
                    .hits
                    .iter()
                    .find(|hit| hit.owner == element.id && hit.part.is_some_and(|part| part.key == craft::ui::value_drag::Slider::THUMB));
                if let Some(thumb) = thumb {
                    // The thumb stays wholly inside the track: its values run between the centres of the two end
                    // thumbs. Naming that span keeps a fraction along `slider:` the same fraction of the scale.
                    target = rect.shrink2(egui::vec2((thumb.bounds.width() * 0.5).min(rect.width() * 0.5), 0.0));
                    ctx.data_mut(|data| data.insert_temp(id.with("span"), target.width()));
                    super::register_hit(ctx, format!("sliderThumb:{}", spec.id), thumb.bounds, hit);
                    hint(ui, element.id, thumb.bounds, row.enabled.then_some(reset_hint.as_str()));
                }
                if let Some(focus) = focus
                    && !focus.stop.text
                {
                    // The shortcut gate tells a focused slider (it owns the vertical arrows) from a text field.
                    super::note_slider_focus(ctx, focus.stop.root, focus.stop.id);
                }
            }
            "sliderValue" => {
                if value.is_none() {
                    value = Some(element.id);
                    // The field already takes focus during the press. Keep tracking its pointer capture even while
                    // it has focus, until a move cancels the click or a stationary release completes it.
                    if real(ui) && stationary_readout_release(ui, element.id, rect, row.enabled && ui.is_enabled() && !keyed && !pending) {
                        reopen_value = Some(element.id);
                    }
                }
                if let Some(focus) = focus {
                    number_focus = Some(focus.stop.root);
                }
                // The value field is "Exposure value"; how to use it is its description.
                let value_name = crate::i18n::tr_format!("{name} value", name = name);
                ctx.accesskit_node_builder(element.id, |node| {
                    node.set_label(value_name);
                    node.set_description(crate::i18n::tr(VALUE_HINT).to_owned());
                });
            }
            _ => {
                hint(ui, element.id, rect, row.enabled.then_some(reset_hint.as_str()));
            }
        }
        let hit = super::WidgetHit { enabled: if prefix == "sliderValue" { row.enabled && ui.is_enabled() } else { hit.enabled }, ..hit };
        super::register_hit(ctx, format!("{prefix}:{}", spec.id), target, hit);
        // the Crop panel's angle was a field of its own, `cropAngleField`: the value part answers to that name too
        if prefix == "sliderValue" && spec.id == CROP_ANGLE {
            super::register_hit(ctx, "cropAngleField", target, hit);
        }
        // `sliderField:` is the editor: it is there while a value is being typed, as the old field was
        if prefix == "sliderValue" && focus.is_some_and(|focus| focus.stop.text) && !giving_back {
            super::register_hit(ctx, format!("sliderField:{}", spec.id), target, hit);
        }
    }
    // The readout goes back to showing the value once a typed edit ends (Return, a step): a field kept
    // focused would send the next Undo to its own text history instead of the photo's.
    if let Some(root) = number_focus
        && giving_back
    {
        super::text_field::blur_id(ctx, root);
    } else if keyed && number_focus.is_none() && ui.input(|input| input.pointer.any_released()) {
        ctx.data_mut(|data| data.insert_temp(pending_key, true));
    }
    if let Some(value_id) = reopen_value {
        // The SDK's stop for the component routes focus to its actual text widget, after the scrub ended.
        super::text_field::focus_id(ctx, value_id);
        ctx.request_repaint();
    }
    ctx.data_mut(|data| data.insert_temp(id.with("engaged"), engaged));
    (track, value)
}

/// The pinned framework treats a stationary hold on a click-and-drag part as a drag. Restore the readout's
/// click when its own primary press is released without moving, pending craft-libs#10848.
fn stationary_readout_release(ui: &Ui, owner: egui::Id, rect: Rect, enabled: bool) -> bool {
    let ctx = ui.ctx();
    let key = owner.with("lc-readout-hold");
    let saved = ctx.data_mut(|data| data.remove_temp::<Option<PressStart>>(key)).flatten();
    if !enabled {
        return false;
    }
    let state = pointer::press_state(ctx);
    let Some(start) = state.press.or(saved).filter(|press| press.button == PointerButton::Primary) else { return false };
    let still = pointer::with_pass_pointer(ctx, |pass| {
        !pass.focus_lost
            && !pass.gesture
            && !pass.events.iter().any(|event| match *event {
                PointerEvent::Moved { at, .. } => at != start.origin,
                PointerEvent::Gone => true,
                _ => false,
            })
    });
    if !still {
        return false;
    }
    if state.buttons.contains(Buttons::PRIMARY) {
        if pointer::held_press_in(ctx, owner).is_some_and(|press| press.origin == start.origin && press.part.is_none()) {
            ctx.data_mut(|data| data.insert_temp(key, Some(start)));
        }
        return false;
    }
    if state.release != Some(PointerButton::Primary) {
        return false;
    }
    let frame = pointer::frame(ctx);
    // Release clears the SDK's capture chain. Use the saved owner and check that the visible readout still contains
    // the release point; resolving a fresh press can instead hit the field's separate text widget.
    frame.time - start.time > MAX_CLICK_TIME && frame.pick_pos == Some(start.origin) && ui.rect_contains_pointer(rect)
}

/// Whether the key named `code` went down in this pass, for the reader `key`, which keeps its own memory of the key
/// being held.
fn key_went_down(ctx: &egui::Context, code: &str, key: egui::Id) -> bool {
    let down = craft::ui::runtime::keys::held(ctx).iter().any(|held| held.code_name() == code);
    let was = ctx.data_mut(|data| {
        let was = data.get_temp::<bool>(key).unwrap_or(false);
        data.insert_temp(key, down);
        was
    });
    down && !was
}

/// Says how to reset the row while the pointer rests on `area` (the caption, the thumb) of the row's part `owner`: the
/// framework's tooltip at the pointer, kept by that part's memory. No probe or second widget goes over the row, and
/// the part's own tooltip stays its own.
fn hint(ui: &Ui, owner: egui::Id, area: Rect, text: Option<&str>) {
    // once a pass per owner: a row drawn twice in one pass (a replay, a second run of its panel) shows one tip
    let pass = ui.ctx().cumulative_pass_nr();
    let shown = owner.with("lc-reset-hint-pass");
    if ui.ctx().data(|data| data.get_temp::<u64>(shown)) == Some(pass) {
        return;
    }
    ui.ctx().data_mut(|data| data.insert_temp(shown, pass));
    let at = ui.ctx().pointer_hover_pos().filter(|at| area.is_finite() && area.contains(*at));
    let pressed = ui.input(|input| input.pointer.any_down());
    let tip = text.map(|text| craft::ui::contract::Tooltip::from(text.to_owned()));
    craft::ui::contract::tooltip::at_pointer(ui, owner, tip.as_ref(), at, pressed);
}

/// How far the value moves over a whole track at the thumb's pace around `value`: the range on a linear track. On
/// the Kelvin temperature it is the track's slope there (100 K per 1 % of the track in the even left half, more and
/// more in the logarithmic right half), not the whole 2000–50000 K range, which made a scrub near daylight about
/// five times coarser than the thumb.
fn track_slope(spec: &ControlSpec, value: f64, kelvin: KelvinScale) -> f64 {
    let at = spec.position_on(value, kelvin);
    let (low, high) = ((at - 0.01).max(0.0), (at + 0.01).min(1.0));
    (spec.value_at_on(high, kelvin) - spec.value_at_on(low, kelvin)) / (high - low)
}

/// The Kelvin temperature's track on `scale` ([`ControlSpec::position_on`]).
fn kelvin_scale(scale: KelvinScale) -> SliderScale {
    match scale {
        KelvinScale::Lightroom => SliderScale::custom(kelvin_position, kelvin_value_at),
        KelvinScale::Logarithmic => SliderScale::custom(kelvin_log_position, kelvin_log_value_at),
        KelvinScale::Mired => SliderScale::custom(kelvin_mired_position, kelvin_mired_value_at),
    }
}

/// The Kelvin temperature's position on `scale` (the framework's scale functions are plain `fn`s, one pair per scale).
fn kelvin_position_on(value: f64, scale: KelvinScale) -> f64 {
    lightcraft_develop::controls::find("wb.temp").map_or(0.0, |spec| spec.position_on(value, scale))
}

fn kelvin_value_at_on(position: f64, scale: KelvinScale) -> f64 {
    lightcraft_develop::controls::find("wb.temp").map_or(6500.0, |spec| spec.value_at_on(position, scale))
}

/// Lightroom's Kelvin track: 2000–7000 K over the left half, logarithmic up to 50000 K ([`ControlSpec::position`]).
fn kelvin_position(value: f64, _min: f64, _max: f64) -> f64 {
    kelvin_position_on(value, KelvinScale::Lightroom)
}

fn kelvin_value_at(position: f64, _min: f64, _max: f64) -> f64 {
    kelvin_value_at_on(position, KelvinScale::Lightroom)
}

fn kelvin_log_position(value: f64, _min: f64, _max: f64) -> f64 {
    kelvin_position_on(value, KelvinScale::Logarithmic)
}

fn kelvin_log_value_at(position: f64, _min: f64, _max: f64) -> f64 {
    kelvin_value_at_on(position, KelvinScale::Logarithmic)
}

fn kelvin_mired_position(value: f64, _min: f64, _max: f64) -> f64 {
    kelvin_position_on(value, KelvinScale::Mired)
}

fn kelvin_mired_value_at(position: f64, _min: f64, _max: f64) -> f64 {
    kelvin_value_at_on(position, KelvinScale::Mired)
}

/// The colour ramp of a coloured track (temperature, tint, the mixer's bands, gradients), drawn in the real
/// slider's groove; a plain track keeps the framework's own.
fn track_face(track: &Track) -> Option<TrackFace<'static>> {
    super::track_stops(track).map(|stops| TrackFace::new(face::Face::new(stops)))
}

/// A passive face: no binding, hit parts, focus stops or accessibility node. The real slider owns the groove's
/// geometry, the thumb, the focus ring, the gestures and the value.
mod face {
    use craft::behavior::{Input, Metrics, Sense};
    use craft::theme::Contrast;
    use craft::ui::contract::{Common, Component, Cx, MeasureCx, PaintUi, Role, Styled as _};
    use craft::ui::primitives::PaintShape;
    use craft::ui::style::{ComponentStyle, DataColor, StyleCx, TrackLook};
    use egui::{Color32, CornerRadius, Rect, Response, Vec2, pos2};

    #[derive(Clone, Debug, PartialEq, ComponentStyle)]
    pub(super) struct FaceStyle {
        #[style(metrics)]
        metrics: Metrics,
        track: TrackLook,
        high_contrast: bool,
    }

    #[derive(Clone, Component)]
    #[component(unregistered)]
    pub(super) struct Face {
        #[common]
        common: Common,
        stops: Vec<Color32>,
    }

    impl Face {
        pub(super) fn new(stops: Vec<Color32>) -> Self {
            Self { common: Common::new(), stops }
        }
    }

    impl Component for Face {
        const ROLE: Role = Role::None;
        const INPUT: Input = Input::Display;
        const PARTS: bool = false;
        const STOPS: bool = false;
        const OVERLAYS: bool = false;
        const SHOWS_LABEL: bool = false;
        type Style = FaceStyle;
        type Output = Response;

        fn style(cx: &StyleCx<'_>, _: FaceStyleKey) -> FaceStyle {
            FaceStyle { metrics: Metrics::new(), track: cx.track(), high_contrast: cx.contrast() == Contrast::High }
        }

        fn measure(&mut self, cx: &MeasureCx<'_, Self>) -> Vec2 {
            Vec2::splat(cx.style.track.thickness)
        }

        fn sense(&self) -> Sense {
            Sense::empty()
        }

        fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
            let track = &cx.style.track;
            // the theme's groove thickness, even when the ramp's own box is taller
            let rect = track.groove(cx.rect);
            let draw = ui.draw();
            if cx.style.high_contrast || cx.state().is_disabled() {
                // colour data never replaces the contrast or disabled cues
                draw.fill(&PaintShape::Rect(rect, CornerRadius::same((track.thickness / 2.0).round() as u8)), cx.resolve(&track.unfilled));
                return;
            }
            let segments = self.stops.len().saturating_sub(1);
            if segments == 0 {
                return;
            }
            // 48 strips whatever the width; the ends follow the slider's value direction
            for i in 0..48 {
                let a = i as f32 / 48.0;
                let b = (i + 1) as f32 / 48.0;
                let position = if cx.flow.is_rtl() { 1.0 - a } else { a };
                let along = position * segments as f32;
                let index = (along.floor() as usize).min(segments - 1);
                if let (Some(from), Some(to)) = (self.stops.get(index), self.stops.get(index + 1)) {
                    let color = crate::widgets::lerp(*from, *to, along - index as f32);
                    let strip =
                        Rect::from_min_max(pos2(rect.left() + rect.width() * a, rect.top()), pos2(rect.left() + rect.width() * b, rect.bottom()));
                    draw.data_fill(&PaintShape::Rect(strip, CornerRadius::ZERO), DataColor::new(color));
                }
            }
        }

        fn finish(self, cx: Cx<'_, Self>) -> Response {
            cx.response.clone()
        }
    }
}

#[cfg(test)]
mod memo_tests {
    use super::*;
    use crate::headless::HeadlessView;

    /// A settled row, with the pointer elsewhere, is not built again, and its parts stay registered for automation
    /// in the passes that replay it.
    #[test]
    fn a_settled_row_is_replayed_and_stays_registered() {
        let ctx = HeadlessView::new().ctx;
        let spec = lightcraft_develop::controls::find("light.exposure").unwrap();
        let mut builds = Vec::new();
        let mut seen = Vec::new();
        for pass in 0..14 {
            let raw = HeadlessView::raw_input(egui::vec2(400.0, 300.0), 1.0, f64::from(pass) / 60.0, vec![]);
            let mut panel = Rect::NOTHING;
            let mut out = ctx.run_ui(raw, |ui| {
                panel = ui.available_rect_before_wrap();
                let _ = slider(ui, spec, 0.5, true, None);
            });
            out.textures_delta.clear();
            let (rects, _) = super::super::take_registries(&ctx);
            builds.push(BUILDS.with(std::cell::Cell::get));
            seen.push((panel, rects.into_iter().find(|(name, _)| name == "slider:light.exposure").map(|(_, rect)| rect)));
        }
        let (settled, last) = (builds[9], builds[13]);
        assert_eq!(settled, last, "the row was built again on a settled pass: {builds:?}");
        for (panel, rect) in &seen[10..] {
            let rect = rect.expect("the replayed row registers its track");
            assert!(panel.contains_rect(rect), "{rect:?} outside {panel:?}");
        }
    }
}
