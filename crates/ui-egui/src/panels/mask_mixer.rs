//! The selected mask's Color Mixer, using the Edit panel's swatches and numeric slider rows.

use craft::behavior::EditEvent;
use egui::{Context, Id, Ui};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{Hsl, MIXER_BANDS, Mixer, controls};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::panels::edit::{SdkSliderDrag, apply_sdk_slider_event, mixer_band_picker};
use crate::state::RightPanel;
use crate::widgets::{SliderRow, slider_field};

pub(super) const GROUP: &str = "maskMixer";
const SET: &str = "mask.setColorSection";

fn active_key() -> Id {
    Id::unique("mask-mixer-interaction")
}

#[derive(Clone, Copy)]
struct Target {
    library: u64,
    photo: PhotoId,
    mask: u32,
}

impl Target {
    fn selected(self, app: &LightcraftApp) -> bool {
        self.library == app.session.library_generation() && app.session.active() == Some(self.photo) && app.session.active_mask == Some(self.mask)
    }

    fn mixer(self, app: &LightcraftApp) -> Option<Mixer> {
        app.session.develop_of(self.photo).and_then(|d| d.masks.iter().find(|m| m.id == self.mask).map(|m| m.mixer))
    }
}

pub(crate) fn cancel(app: &mut LightcraftApp, ctx: &Context) {
    let key = active_key();
    let active = ctx.data_mut(|data| {
        let active = data.get_temp::<SdkSliderDrag>(key);
        data.remove::<Target>(key.with("target"));
        data.remove::<SdkSliderDrag>(key);
        active
    });
    if let Some(active) = active
        && let Err(error) = active.cancel(app)
    {
        app.toast_error(ctx, error);
    }
}

/// Once a row is hidden its SDK gesture no longer receives the release. Retire only its own transaction.
pub(crate) fn frame_begin(app: &mut LightcraftApp, ctx: &Context) {
    let key = active_key();
    let (active, target) = ctx.data(|data| (data.get_temp::<SdkSliderDrag>(key), data.get_temp::<Target>(key.with("target"))));
    let Some(active) = active else { return };
    if !target.is_some_and(|target| target.selected(app) && target.mixer(app).is_some())
        || !active.is_live(app)
        || app.ui.right != RightPanel::Masking
        || !app.ui.mask_group_open(GROUP)
        || app.ui.fullscreen
        || app.ui.dialog.is_some()
        || app.ui.name_edit.is_some()
        || app.recording_shortcut.is_some()
        || crate::panels::notices::blocks_input(app)
        || crate::panels::library_problem::blocks_dialog_input(app)
        || crate::updates_ui::blocks_input(app)
        || !crate::docking::exposed(app, crate::docking::Panel::Tools)
    {
        cancel(app, ctx);
    }
}

/// Cancel before a selection change or an independent edit of the previewed photo. Such an edit can
/// otherwise become part of the preview or commit the preview along with its own change.
pub(crate) fn before_command(app: &mut LightcraftApp, id: &str, params: &Value) {
    // The engine handles Undo and validates commands bearing a serial, including stale preview updates.
    if id == "edit.undo" || (id != "develop.beginInteraction" && params.get("interaction").is_some_and(|value| !value.is_null())) {
        return;
    }
    let Some(ctx) = app.egui_ctx.clone() else { return };
    let key = active_key();
    let Some(target) = ctx.data(|data| {
        data.get_temp::<SdkSliderDrag>(key)?;
        data.get_temp::<Target>(key.with("target"))
    }) else {
        return;
    };
    if crate::app::brush_stroke_ends_before(id) || edits_photo(app, id, params, target.photo) {
        cancel(app, &ctx);
    }
}

fn edits_photo(app: &LightcraftApp, id: &str, params: &Value, photo: PhotoId) -> bool {
    let session = &app.session;
    let active = session.active() == Some(photo);
    let has_ids = params.get("ids").is_some_and(|value| !value.is_null());
    let targets_photo = || session.targets(params).is_ok_and(|ids| ids.contains(&photo));
    let targets_one_photo = || match params.get("id") {
        None | Some(Value::Null) => active,
        Some(id) => id.as_u64() == Some(photo.0),
    };
    match id {
        // Spot writers reject a non-null `ids`. Denoise reads only `id`, and Defringe rejects a null `id`.
        "spot.add" | "spot.update" | "spot.refreshSource" | "spot.delete" => !has_ids && targets_one_photo(),
        "denoise.toggle" | "denoise.photo.model" => targets_one_photo(),
        "aiDefringe.toggle" => !params.get("id").is_some_and(Value::is_null) && targets_one_photo(),
        "spot.findDust" | "spot.findBlemishes" => active && params.get("add").and_then(Value::as_bool) != Some(false),
        // `develop.set` falls back to the active photo and `preset.apply` to the selection.
        // Neither command interprets `id` as a photo ID.
        "develop.set" | "preset.apply" if has_ids => targets_photo(),
        "develop.set" => active,
        "preset.apply" => session.selected().contains(&photo),
        "develop.reset"
        | "develop.updateProcess"
        | "develop.auto"
        | "develop.autoFix"
        | "develop.paste"
        | "develop.pastePrevious"
        | "develop.quickAdjust"
        | "photo.rotateLeft"
        | "photo.rotateRight"
        | "photo.flipHorizontal"
        | "photo.flipVertical"
        | "photo.readMetadataFromFile" => targets_photo(),
        // Film-frame cropping and explicit negative-conversion plans check for an open drag themselves.
        "develop.negative" => params.get("photos").is_none_or(Value::is_null) && active,
        "crop.toFilmFrame"
        | "develop.negativeRoll"
        | "develop.matchExposure"
        | "develop.sync"
        | "develop.autoSync"
        | "develop.copy"
        | "develop.endInteraction"
        | "develop.cancelInteraction" => false,
        // Queries, scheduling and preset management leave the photo and mask selection alone.
        // Saving or updating an effect samples the mask, so those commands must see the restored values.
        "mask.refineDetail"
        | "mask.effects"
        | "mask.toolEffect"
        | "mask.renameEffect"
        | "mask.duplicateEffect"
        | "mask.deleteEffect"
        | "mask.favoriteEffect"
        | "mask.setEffectGroup"
        | "mask.renameEffectGroup"
        | "mask.importEffects"
        | "mask.exportEffects" => false,
        "crop.applySuggestion"
        | "crop.set"
        | "crop.drag"
        | "crop.box"
        | "crop.straighten"
        | "crop.autoStraighten"
        | "crop.aspect"
        | "crop.rotateAspect"
        | "crop.reset"
        | "curve.reset"
        | "curve.applyPreset"
        | "pointColor.pick"
        | "pointColor.delete"
        | "grading.pasteWheel"
        | "grading.setWheelColor"
        | "grading.pickWheelColor"
        | "grading.resetWheel"
        | "redeye.add"
        | "redeye.catchlight"
        | "redeye.delete"
        | "version.create"
        | "version.restore"
        | "version.update"
        | "history.clear"
        | "history.compress"
        | "history.restore"
        | "history.previous"
        | "history.next"
        | "beforeAfter.copyBeforeToAfter"
        | "beforeAfter.swap" => active,
        _ => {
            active
                && (id.starts_with("mask.")
                    || id.starts_with("lensBlur.")
                    || id.starts_with("geometry.")
                    || (id.starts_with("develop.") && lightcraft_engine::find_command(id).is_some_and(|cmd| !cmd.read_only)))
        }
    }
}

#[derive(Clone, Copy)]
struct Visit {
    pass: u64,
    mixer: Mixer,
    epoch: u64,
    band: usize,
    enabled: bool,
}

pub(super) fn show(app: &mut LightcraftApp, ui: &mut Ui, photo: PhotoId, mask: u32) {
    let target = Target { library: app.session.library_generation(), photo, mask };
    // The enclosing group scopes the widgets to this library, photo and mask.
    let key = ui.scope_id().with("mixer-visit");
    let pass = ui.ctx().cumulative_pass_nr();
    let Some(initial) = target.mixer(app) else { return };
    let enabled = ui.is_enabled();
    let real = !super::controls::measuring(ui);
    let mut visit = ui.data(|data| data.get_temp::<Visit>(key)).unwrap_or(Visit { pass, mixer: initial, epoch: 0, band: 0, enabled });
    // A hidden row, another mask, or an external edit/Undo must retire the previous row's draft and gesture.
    if (visit.pass != pass && visit.pass.checked_add(1) != Some(pass)) || visit.mixer != initial || visit.enabled != enabled {
        if real {
            cancel(app, ui.ctx());
        }
        visit.epoch = visit.epoch.wrapping_add(1);
    }

    if let Some(band) = mixer_band_picker(ui, visit.band, false, "maskMixerBand")
        && band != visit.band
    {
        cancel(app, ui.ctx());
        visit.band = band;
        visit.epoch = visit.epoch.wrapping_add(1);
    }
    let Some(mut mixer) = target.mixer(app) else { return };
    let band = visit.band;
    let salt = key.with(visit.epoch);
    type Channel = fn(&mut Hsl) -> &mut f64;
    let channels: [(_, _, Channel); 3] =
        [("hue", "maskMixer.hue", |hsl| &mut hsl.hue), ("sat", "maskMixer.sat", |hsl| &mut hsl.sat), ("lum", "maskMixer.lum", |hsl| &mut hsl.lum)];
    for (name, id, channel) in channels {
        let Some(spec) = controls::find(&format!("mixer.{}.{name}", MIXER_BANDS[band])) else { continue };
        let spec = lightcraft_develop::ControlSpec { id, ..*spec };
        let value = *channel(band_at(&mut mixer, band));
        let row = SliderRow { spec: &spec, value, enabled, label: None, salt, record: None };
        let shown = slider_field(ui, &row);
        if !real || !enabled || !target.selected(app) || !app.ui.mask_group_open(GROUP) {
            continue;
        }
        for event in &shown.events {
            if matches!(event, EditEvent::Begin { .. }) {
                ui.data_mut(|data| data.insert_temp(active_key().with("target"), target));
            }
            let result = apply_sdk_slider_event(app, ui.ctx(), active_key(), &spec, event, |app, value, serial| {
                let Some(mut mixer) = target.mixer(app).filter(|_| target.selected(app)) else { return Ok(()) };
                let old = channel(band_at(&mut mixer, band));
                let value = spec.clamp(value);
                if *old == value {
                    return Ok(());
                }
                *old = value;
                app.run(SET, json!({"id": mask, "section": "mixer", "value": mixer, "interaction": serial})).map(|_| ())
            });
            if let Err(error) = result {
                app.toast_error(ui.ctx(), error);
            }
        }
    }
    if real {
        (visit.pass, visit.mixer, visit.enabled) = (pass, target.mixer(app).unwrap_or(initial), enabled);
        ui.data_mut(|data| data.insert_temp(key, visit));
    }
}

fn band_at(mixer: &mut Mixer, band: usize) -> &mut Hsl {
    match MIXER_BANDS[band] {
        "orange" => &mut mixer.orange,
        "yellow" => &mut mixer.yellow,
        "green" => &mut mixer.green,
        "aqua" => &mut mixer.aqua,
        "blue" => &mut mixer.blue,
        "purple" => &mut mixer.purple,
        "magenta" => &mut mixer.magenta,
        _ => &mut mixer.red,
    }
}
