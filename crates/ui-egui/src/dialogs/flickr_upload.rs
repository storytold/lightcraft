//! File ▸ Share ▸ Flickr…: size, quality, who can see the photos, which album, and what goes with
//! them. OK runs `flickr.upload` in the background ([`crate::flickr`]).

use serde_json::json;

use super::Tokens;
use super::frame::field;
use crate::LightcraftApp;

/// File → Share → Flickr…: size, quality, who can see the photos, and what goes with them.
pub(super) fn flickr_upload_body(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, opts: &mut crate::flickr::UploadDialog) {
    use crate::flickr::{PRIVACY, SIZES};
    // the photos it opened for (they are what goes up, whatever is selected by now)
    let n = if opts.ids.is_empty() { app.session.targets(&json!({})).map_or(0, |ids| ids.len()) } else { opts.ids.len() };
    let status = app.session.execute("flickr.status", &json!({})).unwrap_or_default();
    let name = status["fullname"].as_str().filter(|s| !s.trim().is_empty()).or(status["username"].as_str()).unwrap_or_default().to_string();
    ui.label(
        egui::RichText::new(crate::i18n::tr_format!("Upload {n} photo{} to Flickr as {name}", if n == 1 { "" } else { "s" }, n = n, name = name))
            .color(t.text_dim),
    );
    // what the photos go up with, so nothing has to be fixed on flickr.com afterwards
    let several = n > 1;
    field(ui, "Title", |ui| {
        crate::text_field::TextField::singleline("field:flickrTitle", &mut opts.title)
            .label(crate::i18n::tr("Title"))
            .hint(crate::i18n::tr(if several { "Each photo's own title, else its file name" } else { "The photo's file name" }))
            .width(320.0)
            .show(ui);
    });
    field(ui, "Description", |ui| {
        crate::text_field::TextField::multiline("field:flickrDescriptionText", &mut opts.description_text)
            .label(crate::i18n::tr("Description"))
            .hint(crate::i18n::tr(if several { "Each photo's own caption" } else { "No description" }))
            .width(320.0)
            .rows(3)
            .show(ui);
    });
    if several && (!opts.title.trim().is_empty() || !opts.description_text.trim().is_empty()) {
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!("The title and description typed here go with all {n} photos.", n = n))
                .size(11.0)
                .color(t.text_dim),
        );
    }
    field(ui, "Size", |ui| {
        // (pixel sizes read the same in every language)
        let keys: Vec<String> = SIZES.iter().map(|(v, _)| format!("size{v}")).collect();
        let items: Vec<(u32, &str, &str)> = SIZES.iter().zip(&keys).map(|((v, l), k)| (*v, *l, k.as_str())).collect();
        if let Some(v) = crate::widgets::boxed_menu_dropdown(ui, "flickrSize", "Size", &items, opts.long_edge, 160.0) {
            opts.long_edge = v;
        }
    });
    field(ui, "Quality", |ui| {
        ui.add(egui::DragValue::new(&mut opts.quality).range(1..=100));
    });
    field(ui, "Visibility", |ui| {
        let items: Vec<(&str, &str, &str)> = PRIVACY.iter().map(|(v, l)| (*v, *l, *v)).collect();
        let current = PRIVACY.iter().map(|(v, _)| *v).find(|v| *v == opts.privacy).unwrap_or("public");
        if let Some(v) = crate::widgets::boxed_menu_dropdown(ui, "flickrPrivacy", "Visibility", &items, current, 180.0) {
            opts.privacy = v.to_string();
        }
    });
    field(ui, "Album", |ui| {
        let albums = app.flickr.albums.clone().unwrap_or_default();
        let loading = app.flickr.albums_loading;
        let current = albums.iter().find(|(id, _, _)| *id == opts.album).map(|(_, title, _)| title.clone());
        // an album that is gone since it was chosen: none
        if current.is_none() && !opts.album.is_empty() && app.flickr.albums.is_some() {
            opts.album.clear();
        }
        let none = crate::i18n::tr("None").to_string();
        let new = crate::i18n::tr("New Album…").to_string();
        let shown = if opts.new_album { new.clone() } else { current.unwrap_or(none.clone()) };
        // Some(None): no album; Some(Some(id)): that one
        let mut pick: Option<Option<String>> = None;
        let mut make_new = false;
        let (in_none, in_new, chosen) = (!opts.new_album && opts.album.is_empty(), opts.new_album, opts.album.clone());
        crate::widgets::dropdown_menu(ui, "combo:flickrAlbum", crate::i18n::tr("Album"), &shown, Some(220.0), |ui| {
            if crate::widgets::menu_row(ui, "flickrAlbumNone", Some("item:flickrNoAlbum"), &none, None, in_none, true) {
                pick = Some(None);
            }
            if crate::widgets::menu_row(ui, "flickrAlbumNew", Some("item:flickrNewAlbum"), &new, None, in_new, true) {
                make_new = true;
            }
            if !albums.is_empty() {
                crate::widgets::menu_divider(ui);
            }
            for (id, title, photos) in &albums {
                let title = if title.trim().is_empty() { id.clone() } else { title.clone() };
                let count = photos.to_string();
                if crate::widgets::menu_row(ui, ("flickrAlbum", id.as_str()), None, &title, Some(&count), !in_new && chosen == *id, true) {
                    pick = Some(Some(id.clone()));
                }
            }
            if loading && albums.is_empty() {
                crate::widgets::menu_row(ui, "flickrAlbumLoading", None, crate::i18n::tr("Loading albums…"), None, false, false);
            }
        });
        if let Some(choice) = pick {
            opts.album = choice.unwrap_or_default();
            opts.new_album = false;
        }
        if make_new && !opts.new_album {
            opts.album.clear();
            opts.new_album = true;
            // the name field takes the focus
            ui.memory_mut(|m| m.request_focus(crate::text_field::id("field:flickrNewAlbum")));
        }
        if loading {
            ui.spinner();
        }
    });
    if opts.new_album {
        field(ui, "Album name", |ui| {
            crate::text_field::TextField::singleline("field:flickrNewAlbum", &mut opts.new_album_title)
                .label(crate::i18n::tr("Album name"))
                .hint(crate::i18n::tr("Name of the new album"))
                .width(220.0)
                .show(ui);
        });
        ui.label(
            egui::RichText::new(crate::i18n::tr("Flickr makes the album with the first photo that goes up as its cover."))
                .size(11.0)
                .color(t.text_dim),
        );
    }
    if let Some(e) = &app.flickr.albums_error {
        ui.label(egui::RichText::new(format!("{} {e}", crate::i18n::tr("Couldn't read your Flickr albums:"))).size(11.0).color(t.caution));
    }
    // a typed description is what goes up: the caption choice only matters while it's empty
    let typed = !opts.description_text.trim().is_empty();
    for (value, id, label, enabled) in [
        (&mut opts.tags, "flickrTags", "Keywords as tags", true),
        (&mut opts.description, "flickrDescription", "Caption as description", !typed),
        (&mut opts.remove_location, "flickrRemoveLocation", "Remove location info", true),
        (&mut opts.hidden, "flickrHidden", "Hide from public searches", true),
    ] {
        let r = ui.add_enabled(enabled, egui::Checkbox::new(value, crate::i18n::tr(label)));
        crate::widgets::register(ui, format!("check:{id}"), r.rect);
    }
    ui.label(egui::RichText::new(crate::i18n::tr("Each photo goes up with its edits as a JPEG.")).size(11.0).color(t.text_dim));
}
