use super::{LightcraftApp, Tokens, json};
use craft::ui::buttons::{Button, Link};
use craft::ui::contract::{Props as _, Show as _};

fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

fn register(ui: &egui::Ui, id: &str, response: &egui::Response) {
    if !measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

/// The SDK owns activation; host services still own opening the browser.
fn sam_link(ui: &mut egui::Ui, id: &str, label: &str, url: &str) -> bool {
    // Do not set Link::url: that would also dispatch an SDK browser action.
    let shown = Link::new(crate::i18n::tr(label).to_owned()).id_salt(id).show(ui);
    let clicked = !measuring(ui) && shown.clicked();
    let response = shown.response.on_hover_text(url);
    register(ui, id, &response);
    clicked
}

fn sam_button(ui: &mut egui::Ui, id: &str, label: &str) -> bool {
    let shown = Button::new(crate::i18n::tr(label).to_owned()).id_salt(id).show(ui);
    register(ui, id, &shown.response);
    !measuring(ui) && shown.clicked()
}

/// Render a download snapshot without starting work. Cancellation stays with the caller.
fn sam_download(ui: &mut egui::Ui, d: &lightcraft_engine::segment::DownloadStatus) -> bool {
    let gb = |b: u64| b as f64 / 1e9;
    let size = lightcraft_engine::segment::size_text;
    // the tokenizer files alone would read "0.00 / 0.00 GB"
    let amount =
        if d.total < 100_000_000 { format!("{} / {}", size(d.done), size(d.total)) } else { format!("{:.2} / {:.2} GB", gb(d.done), gb(d.total)) };
    let text = format!("{amount} · {}", d.file);
    // Keep the shared app progress renderer and its established automation/accessibility contract.
    let mut progress = crate::progress::Progress::new(crate::progress::fraction_of(d.done, d.total)).label(text);
    if !measuring(ui) {
        progress = progress.widget("progress:samDownload");
    }
    progress.show(ui);
    let cancel = sam_button(ui, "button:samCancel", "Cancel Download");
    ui.label(
        egui::RichText::new(crate::i18n::tr("You can close this: the download continues, and resumes if interrupted."))
            .color(Tokens::get(ui.ctx()).text_dim),
    );
    if !measuring(ui) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    cancel
}

/// The kind of mask a SAM 3 dialog is for: the one it starts afterwards, or `object` for anything else that selects the
/// object at a point.
pub(super) fn needed_for(then: Option<&(String, String)>, objects: bool) -> Option<&str> {
    if objects { Some("object") } else { then.map(|(kind, _)| kind.as_str()) }
}

/// Whether the dialog, opened for the mask kind `then` (`None`: for the model itself), is about the whole model, which
/// selects at a point as the public download does not: an Object mask needs it, and with the public download installed
/// and a mirror of the user's for the whole one, that is what is left to get.
pub(super) fn wants_objects(sam: &lightcraft_engine::segment::Segmenter, then: Option<&str>) -> bool {
    match then {
        Some(kind) => kind == "object",
        None => sam.only_descriptions() && sam.downloadable(true),
    }
}

/// The model asked for isn't there, no download runs and none can bring it: installing it by hand is all the dialog can
/// offer.
pub(super) fn sam_by_hand(sam: &lightcraft_engine::segment::Segmenter, objects: bool) -> bool {
    !sam.ready(objects) && !sam.download_status().running && !sam.downloadable(objects)
}

/// Where Meta gives access to the whole model.
const SAM_PAGE: &str = "https://huggingface.co/facebook/sam3";

/// The model installation guide.
const SAM_HELP: &str = "https://github.com/storytold/lightcraft/blob/main/docs/ai-masks.md#getting-the-model";

/// Open the configured SAM 3 folder itself; revealing a file opens its parent instead.
pub(crate) fn show_model_folder(app: &mut LightcraftApp) -> Result<serde_json::Value, String> {
    let dir = app.session.segmenter.dir.as_ref().ok_or("no folder is set for the SAM 3 model")?;
    let path = dir.to_str().ok_or("the model folder path is not valid UTF-8")?;
    let open = app.services.open_with.as_mut().ok_or("opening model folders is not available here")?;
    // Create only after the host action is available. Existing model files are left alone.
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(target_os = "linux")]
    if let Some(open_folder) = app.services.open_model_folder.clone() {
        let path = path.to_string();
        let folder = path.clone();
        crate::tasks::spawn(
            app,
            "Show in File Manager",
            Some("openModelFolder"),
            move || open_folder(&folder),
            |app, ctx, result| {
                if let Err(e) = result {
                    app.toast_error(ctx, e);
                }
            },
        )?;
        return Ok(json!({"path": path, "background": true}));
    }
    open(path, "")?;
    Ok(json!({"path": path}))
}

/// The licence and what taking the model means.
fn sam_license(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use lightcraft_engine::segment::{LICENSE_NAME, LICENSE_URL};
    ui.label(
        egui::RichText::new(format!(
            "{} {LICENSE_NAME} — {}",
            crate::i18n::tr("Licence:"),
            crate::i18n::tr("Meta's terms, not LightCraft's. Downloading it means accepting them.")
        ))
        .color(Tokens::get(ui.ctx()).text_label),
    );
    if sam_link(ui, "link:samLicense", "Read the SAM License", LICENSE_URL) {
        let _ = crate::links::open(app, LICENSE_URL);
    }
}

/// What a download of `bytes` takes, and where it goes.
fn sam_size(app: &LightcraftApp, ui: &mut egui::Ui, bytes: u64) {
    let dir = app.session.segmenter.dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default();
    let size = lightcraft_engine::segment::size_text(bytes);
    ui.label(format!("{} {size}, {} {dir}", crate::i18n::tr("A one-time download of about"), crate::i18n::tr("saved in")));
}

/// Getting the whole model from Meta, step by step, with the page, the folder and the guide a click away.
fn sam_steps(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let open = |app: &mut LightcraftApp, ui: &egui::Ui, url: &str| {
        if let Err(e) = crate::links::open(app, url) {
            app.toast(ui.ctx(), e);
        }
    };
    ui.label(crate::i18n::tr("1. On Meta's model page, sign in to Hugging Face (a free account) and accept the licence."));
    if sam_link(ui, "link:samPage", "Open Meta's Model Page", SAM_PAGE) {
        open(app, ui, SAM_PAGE);
    }
    ui.label(crate::i18n::tr("2. Wait for Meta to approve the request. The page says when you have access."));
    ui.label(crate::i18n::tr("3. From the page's Files tab, download model.safetensors, vocab.json and merges.txt."));
    ui.label(crate::i18n::tr("4. Put the three files in the model folder. They work as soon as they are there."));
    ui.horizontal_wrapped(|ui| {
        if app.session.segmenter.dir.is_some()
            && crate::menus::ui_enabled(app, "app.openSamModelFolder")
            && sam_button(ui, "button:samFolder", crate::menus::reveal_label())
            && let Err(e) = app.run("app.openSamModelFolder", json!({}))
        {
            app.toast_error(ui.ctx(), e);
        }
        if sam_link(ui, "link:samHelp", "How to install the model", SAM_HELP) {
            open(app, ui, SAM_HELP);
        }
    });
}

/// The SAM 3 dialog: what the model is, its size and licence, and the download's progress, or how to get it by hand.
/// `then`: the kind of mask it was opened for ([`needed_for`]), `None` for the model itself.
pub(super) fn sam_model_body(app: &mut LightcraftApp, ui: &mut egui::Ui, then: Option<&str>, error: Option<&str>) {
    use lightcraft_engine::segment::MODEL_BYTES;
    let t = Tokens::get(ui.ctx());
    let seg = &app.session.segmenter;
    let objects = wants_objects(seg, then);
    let d = seg.download_status();
    let only_descriptions = seg.only_descriptions();
    if d.running {
        ui.label(crate::i18n::tr("LightCraft is downloading SAM 3, Meta's segmentation model."));
        ui.add_space(craft::ui::runtime::env::Env::of(ui).tokens.space.gap.row);
        if sam_download(ui, &d) {
            app.session.segmenter.cancel_download();
        }
        return;
    }
    if seg.ready(objects) {
        ui.label(crate::i18n::tr(crate::app::sam_installed_text(only_descriptions)));
        // opened for the model itself: what is left to get
        if only_descriptions && then.is_none() {
            ui.label(crate::i18n::tr(
                "Object masks, and Subject on photos without people or animals, need the whole model. It replaces the installed one.",
            ));
            sam_size(app, ui, MODEL_BYTES);
            sam_license(app, ui);
            sam_steps(app, ui);
        }
        return;
    }
    if seg.downloadable(objects) {
        // (kept from the first look until it is agreed to or refused, and shown as kept: a press agrees to what was on
        // screen, and the engine refuses it when the download is another one by then)
        let now = crate::state::SamOffer { bytes: seg.download_bytes(), objects: seg.downloadable(true) };
        let offer = *app.ui.sam_offered.get_or_insert(now);
        ui.label(crate::i18n::tr(if offer.objects {
            "Object and Describe masks use SAM 3, Meta's segmentation model. It isn't part of LightCraft, and everything else works without it."
        } else {
            "Subject, Sky and Describe masks use SAM 3, Meta's segmentation model. It isn't part of LightCraft, and everything else works without it. Object masks need a larger download from Meta."
        }));
        sam_size(app, ui, offer.bytes);
        sam_license(app, ui);
    } else {
        let smaller = seg.downloadable(false) && !seg.ready(false);
        ui.label(crate::i18n::tr("Object masks need the whole SAM 3 model, Meta's segmentation model. LightCraft can't download it for you: Meta gives access to each person."));
        sam_size(app, ui, MODEL_BYTES);
        sam_license(app, ui);
        sam_steps(app, ui);
        if smaller {
            ui.label(
                egui::RichText::new(crate::i18n::tr(
                    "Subject, Sky and Describe masks work with a smaller download that needs no account: Settings → AI Masks.",
                ))
                .color(t.text_dim),
            );
        }
    }
    if let Some(e) = error.map(str::to_string).or(d.error) {
        ui.label(egui::RichText::new(format!("{} {e}", crate::i18n::tr("The download didn't work:"))).color(t.error));
    }
}

#[cfg(test)]
#[path = "sam_model_port155_tests.rs"]
mod sam_model_port155_tests;
