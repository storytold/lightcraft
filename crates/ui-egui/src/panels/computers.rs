//! Other Computers, in two places: Settings ▸ Other Computers (this computer as the others see it, pairing,
//! the paired computers) and the window the top bar's two-screens icon opens, which takes the owner through
//! pairing step by step. Both show the same state and change it only through the `peer.*` commands
//! (docs/library-sync.md).

use egui::RichText;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::dialogs::settings::{heading, hint, row};
use crate::i18n::{tr, tr_format};
use crate::theme::Tokens;

/// What a paired computer gives this one besides the catalog, as offered.
const CONTENT: [(&str, &str); 3] = [("catalogOnly", "Catalog only"), ("smartPreviews", "Smart Previews"), ("originals", "Originals")];

/// Run a command (an engine one, or a window's such as `dialog.pairComputer`), saying why when it fails.
fn run(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: Value) {
    if let Err(e) = app.run(id, p) {
        app.toast(ctx, e);
    }
}

/// A text kept between frames while it is typed.
fn buffer(ui: &egui::Ui, key: &str, start: &str) -> (egui::Id, String) {
    let id = egui::Id::unique("computers").with(key);
    (id, ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| start.to_string()))
}

pub fn settings_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "Other Computers");
    hint(
        ui,
        t,
        "Pair this computer with your others on the same network to sync this library with them directly: no server, and nothing leaves your network. Each computer chooses what it takes from the others besides the catalog.",
    );
    if cfg!(target_arch = "wasm32") {
        hint(ui, t, "Syncing with other computers needs the desktop app.");
        return;
    }
    let ctx = ui.ctx().clone();
    let info = match app.session.execute("peer.info", &json!({})) {
        Ok(v) => v,
        Err(e) => {
            hint(ui, t, &e.to_string());
            return;
        }
    };
    // ---- this computer
    heading(ui, t, "This Computer");
    let current = info["name"].as_str().unwrap_or_default().to_string();
    let (key, mut name) = buffer(ui, "name", &current);
    row(ui, t, "Name", |ui| {
        let shown = crate::text_field::TextField::singleline("field:computerName", &mut name).width(240.0).show(ui);
        if shown.committed() && name.trim() != current {
            run(app, &ctx, "peer.setName", json!({"name": name.trim()}));
        }
        if shown.cancelled() {
            name = current.clone();
        }
    });
    ui.data_mut(|d| d.insert_temp(key, name));
    hint(ui, t, "Shown to the other computers on this network while you pair them. Choose a name that tells your computers apart.");
    row(ui, t, "Fingerprint", |ui| {
        let fp = info["fingerprint"].as_str().unwrap_or_default();
        let r = ui.label(RichText::new(fp).monospace().color(t.text));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, tr_format!("Fingerprint {fp}", fp = fp)));
    });
    // ---- pairing
    heading(ui, t, "Pairing");
    let visible = info["visible"] == json!(true);
    if visible {
        let port = info["port"].as_u64().unwrap_or_default();
        hint(
            ui,
            t,
            &tr_format!(
                "Open for pairing for two minutes. On the other computer, choose this one below, or type this computer's address and port {port}.",
                port = port
            ),
        );
        if crate::widgets::text_button(ui, "stopPairing", "Stop Pairing", false).clicked() {
            run(app, &ctx, "peer.visible", json!({"on": false}));
        }
    } else if crate::widgets::text_button(ui, "pairComputer", "Pair a Computer…", false).clicked() {
        run(app, &ctx, "peer.visible", json!({"on": true}));
    }
    if visible {
        let nearby = info["nearby"].as_array().cloned().unwrap_or_default();
        if nearby.is_empty() {
            hint(ui, t, "No other computer open for pairing is in sight yet.");
        }
        for (i, n) in nearby.iter().enumerate() {
            let shown = n["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("LightCraft computer");
            ui.horizontal(|ui| {
                ui.label(RichText::new(shown).color(t.text));
                if crate::widgets::text_button(ui, &format!("pairNearby-{i}"), "Pair", false).clicked() {
                    run(app, &ctx, "peer.pair", json!({"instance": n["instance"], "wait": false}));
                }
            });
        }
        let (key, mut address) = buffer(ui, "address", "");
        row(ui, t, "Address", |ui| {
            crate::text_field::TextField::singleline("field:pairAddress", &mut address).hint("192.168.1.20:52000").width(200.0).show(ui);
            if crate::widgets::text_button(ui, "pairAddress", "Pair", false).clicked() && !address.trim().is_empty() {
                run(app, &ctx, "peer.pair", json!({"address": address.trim(), "wait": false}));
            }
        });
        ui.data_mut(|d| d.insert_temp(key, address));
    }
    // codes to compare, and how pairings ended
    for p in info["pairing"].as_array().cloned().unwrap_or_default() {
        let other = p["name"].as_str().unwrap_or_default();
        ui.add_space(6.0);
        if p["waitingForYou"] == json!(true) {
            code_view(app, ui, t, &ctx, &p);
        } else {
            match p["outcome"].as_str() {
                Some("paired") => hint(ui, t, &tr_format!("Paired with {other}.", other = other)),
                Some(why) => hint(ui, t, &tr_format!("Not paired with {other}: {why}", other = other, why = why)),
                None => hint(ui, t, &tr_format!("Waiting for {other} to answer…", other = other)),
            }
        }
    }
    // ---- paired computers
    heading(ui, t, "Paired Computers");
    if !paired_list(app, ui, t, &ctx, &info, None) {
        hint(ui, t, "None yet.");
    }
    hint(ui, t, "Forgetting a computer stops syncing with it; what came from it stays in this library.");
    last_report(ui, t, &info);
}

/// The code a pairing waits on, named for screen readers and said once, with the owner's two answers.
fn code_view(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, ctx: &egui::Context, p: &Value) {
    let id = p["id"].as_u64().unwrap_or_default();
    let other = p["name"].as_str().unwrap_or_default();
    let code = p["code"].as_str().unwrap_or_default();
    let r = ui.label(RichText::new(code).font(t.semibold(28.0)).color(t.text));
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, tr_format!("Pairing code {code}", code = code)));
    // (said once, when the code appears: it is what the owner has to compare)
    let said = egui::Id::unique("computers-said").with(id);
    if !ui.data(|d| d.get_temp::<bool>(said).unwrap_or(false)) {
        ui.data_mut(|d| d.insert_temp(said, true));
        app.toast(ctx, tr_format!("Pairing code {code}: check that {other} shows the same code", code = code, other = other));
    }
    hint(ui, t, &tr_format!("Check that {other} shows the same code, then answer on both computers.", other = other));
    ui.horizontal(|ui| {
        if crate::widgets::text_button(ui, &format!("codesMatch-{id}"), "The Codes Match", false).clicked() {
            run(app, ctx, "peer.confirmPair", json!({"id": id, "accept": true, "wait": false}));
        }
        if crate::widgets::text_button(ui, &format!("codesDiffer-{id}"), "They Don't Match", false).clicked() {
            run(app, ctx, "peer.confirmPair", json!({"id": id, "accept": false, "wait": false}));
        }
    });
}

/// The paired computers (only the one with fingerprint `only`, when given), each with what this computer takes
/// from it, automatic sync, Sync Now and Forget. Whether any was shown.
fn paired_list(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, ctx: &egui::Context, info: &Value, only: Option<&str>) -> bool {
    let paired: Vec<Value> =
        info["paired"].as_array().cloned().unwrap_or_default().into_iter().filter(|p| only.is_none_or(|f| p["fingerprint"] == json!(f))).collect();
    for (i, p) in paired.iter().enumerate() {
        let device = p["fingerprint"].as_str().unwrap_or_default().to_string();
        let name = p["name"].as_str().unwrap_or_default();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(name).font(t.semibold(13.0)).color(t.text));
            ui.label(RichText::new(&device).monospace().size(11.0).color(t.text_dim));
        });
        let last = p["lastSync"]
            .as_str()
            .map_or_else(|| tr("Never synced").to_string(), |at| tr_format!("Last synced {at}", at = lightcraft_catalog::dates::display_time(at)));
        let state = if p["syncing"] == json!(true) { tr("Syncing…").to_string() } else { last };
        hint(ui, t, &state);
        row(ui, t, "Takes from it", |ui| {
            let current = p["content"].as_str().unwrap_or("smartPreviews");
            for (j, (id, label)) in CONTENT.iter().enumerate() {
                if crate::widgets::text_button(ui, &format!("content-{i}-{j}"), label, current == *id).clicked() && current != *id {
                    run(app, ctx, "peer.set", json!({"device": device, "content": id}));
                }
            }
        });
        let mut auto = p["auto"] == json!(true);
        if crate::dialogs::settings::check(ui, &format!("autoSync-{i}"), &mut auto, "Sync automatically when both are on this network") {
            run(app, ctx, "peer.set", json!({"device": device, "auto": auto}));
        }
        ui.horizontal(|ui| {
            if crate::widgets::text_button(ui, &format!("syncNow-{i}"), "Sync Now", false).clicked() {
                run(app, ctx, "peer.sync", json!({"device": device, "wait": false}));
            }
            if only.is_none() && crate::widgets::text_button(ui, &format!("forget-{i}"), "Forget", false).clicked() {
                run(app, ctx, "peer.forget", json!({"device": device}));
            }
        });
    }
    !paired.is_empty()
}

/// How the last sync went.
fn last_report(ui: &mut egui::Ui, t: &Tokens, info: &Value) {
    if let Some(last) = info["reports"].as_array().and_then(|r| r.last()) {
        let computer = last["computer"].as_str().unwrap_or_default();
        let text = if last["ok"] == json!(true) {
            let got = &last["report"]["received"];
            tr_format!(
                "Last sync with {computer}: {created} added, {updated} updated, {removed} removed, {files} files",
                computer = computer,
                created = got["created"].as_u64().unwrap_or(0),
                updated = got["updated"].as_u64().unwrap_or(0),
                removed = got["removed"].as_u64().unwrap_or(0),
                files = last["report"]["files"].as_u64().unwrap_or(0)
            )
        } else {
            tr_format!("Sync with {computer} failed: {why}", computer = computer, why = last["error"].as_str().unwrap_or_default())
        };
        ui.add_space(6.0);
        hint(ui, t, &text);
    }
}

// ------------------------------------------------------------------------------- the top bar's panel

/// The egui id of the panel the top bar's two-screens icon opens (`panel.computers` toggles it).
pub fn popover_id() -> egui::Id {
    egui::Id::unique("computers-popover")
}

/// A section's small capitals title.
fn section(ui: &mut egui::Ui, t: &Tokens, title: &str) {
    ui.add_space(2.0);
    ui.label(RichText::new(tr(title).to_uppercase()).font(t.semibold(11.0)).color(t.text_label));
}

/// The drive holding the library: (free, total) bytes, read at most every two seconds.
fn library_drive(app: &LightcraftApp, ui: &egui::Ui) -> Option<(u64, u64)> {
    let dir = app.session.library.as_ref().filter(|l| l.on_disk)?.dir.clone();
    let key = egui::Id::unique("computers-drive");
    let now = ui.input(|i| i.time);
    if let Some((at, free, total)) = ui.data(|d| d.get_temp::<(f64, u64, u64)>(key))
        && now - at < 2.0
    {
        return Some((free, total));
    }
    let space = lightcraft_engine::disk_space::read(&dir)?;
    ui.data_mut(|d| d.insert_temp(key, (now, space.available, space.total)));
    Some((space.available, space.total))
}

fn status_row(ui: &mut egui::Ui, t: &Tokens, icon: Option<(crate::icons::Icon, egui::Color32)>, text: &str) {
    ui.horizontal_top(|ui| {
        match icon {
            Some((icon, colour)) => {
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, icon, colour);
            }
            None => {
                ui.add(egui::Spinner::new().size(16.0).color(t.accent));
            }
        }
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(text).color(t.text)).wrap());
        });
    });
}

/// The panel under the top bar's two-screens icon: this library and its drive, the paired computers, this
/// computer on the network, and how sync stands.
pub fn popover(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    ui.set_width(360.0);
    ui.spacing_mut().item_spacing.y = 6.0;
    let ctx = ui.ctx().clone();
    let info = match app.session.execute("peer.info", &json!({})) {
        Ok(v) => v,
        Err(e) => {
            hint(ui, t, &e.to_string());
            return;
        }
    };
    // ---- this library
    section(ui, t, "This Library");
    let photos = app.session.catalog.photos().filter(|p| !p.local).count();
    let albums = app.session.catalog.albums().filter(|a| !a.folder).count();
    ui.label(RichText::new(tr_format!("Holds {photos} photos in {albums} albums.", photos = photos, albums = albums)).color(t.text));
    let sharing = app.session.sharing();
    let (shared_albums, shared_photos) = (sharing["sharedAlbums"].as_u64().unwrap_or(0), sharing["sharedPhotos"].as_u64().unwrap_or(0));
    let shares = if shared_albums == 0 {
        tr("Nothing is shared with your computers yet: right-click an album or folder and choose Share with Other Computers.").to_string()
    } else {
        tr_format!(
            "Shares {albums} albums and {photos} photos with your computers; the rest stays here.",
            albums = shared_albums,
            photos = shared_photos
        )
    };
    ui.add(egui::Label::new(RichText::new(shares).size(11.5).color(t.text_label)).wrap());
    if let Some((free, total)) = library_drive(app, ui).filter(|(_, total)| *total > 0) {
        let used = total.saturating_sub(free);
        let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
        ui.painter().rect_filled(bar, 3.0, t.field_border);
        let filled = egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * (used as f32 / total as f32).clamp(0.0, 1.0), bar.height()));
        ui.painter().rect_filled(filled, 3.0, t.accent);
        ui.horizontal(|ui| {
            let used_text = tr_format!(
                "{used} used of {total}",
                used = crate::panels::notices::size_words(used),
                total = crate::panels::notices::size_words(total)
            );
            ui.label(RichText::new(used_text).size(11.5).color(t.text_label));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(tr_format!("{free} free", free = crate::panels::notices::size_words(free))).size(11.5).color(t.text_label));
            });
        });
    }
    ui.separator();
    // ---- the paired computers
    section(ui, t, "Your Computers");
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
        crate::icons::paint(ui.painter(), r, crate::icons::Icon::Computers, t.icon);
        ui.vertical(|ui| {
            let paired = info["paired"].as_array().cloned().unwrap_or_default();
            if paired.is_empty() {
                ui.label(RichText::new(tr("No computer is paired with this one yet.")).color(t.text_label));
            }
            for (i, p) in paired.iter().enumerate() {
                let device = p["fingerprint"].as_str().unwrap_or_default().to_string();
                let name = p["name"].as_str().unwrap_or_default();
                let state = if p["syncing"] == json!(true) {
                    tr("Syncing…").to_string()
                } else {
                    p["lastSync"].as_str().map_or_else(
                        || tr("Never synced").to_string(),
                        |at| tr_format!("Last synced {at}", at = lightcraft_catalog::dates::display_time(at)),
                    )
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).font(t.semibold(13.0)).color(t.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let syncing = p["syncing"] == json!(true);
                        if !syncing && crate::widgets::text_button(ui, &format!("popoverSync-{i}"), "Sync Now", false).clicked() {
                            run(app, &ctx, "peer.sync", json!({"device": device, "wait": false}));
                        }
                    });
                });
                ui.add(egui::Label::new(RichText::new(state).size(11.5).color(t.text_dim)).wrap());
            }
            let pair = crate::button::Button::new("Pair a Computer…").kind(crate::button::Kind::Ghost).widget("button:popoverPair").show(ui);
            if pair.clicked() {
                run(app, &ctx, "dialog.pairComputer", json!({}));
            }
        });
    });
    ui.separator();
    // ---- this computer on the network
    section(ui, t, "Network");
    let port = info["port"].as_u64();
    let address = match (info["address"].as_str(), port) {
        (Some(ip), Some(port)) => format!("{ip}:{port}"),
        (Some(ip), None) => ip.to_string(),
        (None, _) => tr("Not connected to a network").to_string(),
    };
    let visible_for = info["visibleFor"].as_u64().unwrap_or(0);
    let open = if info["visible"] == json!(true) {
        tr_format!("Yes, for {m}:{s:02}", m = visible_for / 60, s = visible_for % 60)
    } else {
        tr("No").to_string()
    };
    let discovery = if info["discovering"] == json!(true) { tr("On") } else { tr("Off") };
    egui::Grid::new("computers-network").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (label, value, mono) in [
            ("This computer", info["name"].as_str().unwrap_or_default().to_string(), false),
            ("Address", address, true),
            ("Fingerprint", info["fingerprint"].as_str().unwrap_or_default().to_string(), true),
            ("Open for pairing", open, false),
            ("Network discovery", discovery.to_string(), false),
        ] {
            ui.label(RichText::new(tr(label)).size(11.5).color(t.text_label));
            let text = RichText::new(&value).size(11.5).color(t.text);
            let r = ui.label(if mono { text.monospace() } else { text });
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{} {value}", tr(label))));
            ui.end_row();
        }
    });
    ui.separator();
    // ---- how sync stands
    let badge = app.session.peer_badge();
    let paired = info["paired"].as_array().map_or(0, Vec::len);
    let last = info["reports"].as_array().and_then(|r| r.last()).cloned();
    if badge.asking {
        status_row(ui, t, Some((crate::icons::Icon::Warning, t.caution)), tr("A computer asks to pair: compare the code"));
        if crate::button::Button::new("Compare the Code…").kind(crate::button::Kind::Primary).widget("button:popoverCompare").show(ui).clicked() {
            run(app, &ctx, "dialog.pairComputer", json!({}));
        }
    } else if badge.syncing {
        let who: Vec<&str> =
            info["paired"].as_array().into_iter().flatten().filter(|p| p["syncing"] == json!(true)).filter_map(|p| p["name"].as_str()).collect();
        status_row(ui, t, None, &tr_format!("Syncing with {names}…", names = who.join(", ")));
    } else if paired == 0 {
        status_row(ui, t, Some((crate::icons::Icon::Info, t.icon)), tr("Not synced: pair a computer to sync this library with it"));
    } else if let Some(last) = last.clone().filter(|l| l["ok"] == json!(false)) {
        let text = tr_format!(
            "Last sync with {computer} failed: {why}",
            computer = last["computer"].as_str().unwrap_or_default(),
            why = last["error"].as_str().unwrap_or_default()
        );
        status_row(ui, t, Some((crate::icons::Icon::Warning, t.caution)), &text);
    } else if badge.unsynced {
        status_row(ui, t, Some((crate::icons::Icon::Clock, t.icon)), tr("Changes made here aren't synced yet"));
    } else {
        let took = last.as_ref().and_then(|l| l["report"]["ms"]["total"].as_u64());
        let text = match took {
            Some(ms) => tr_format!("Synced with your computers (the last sync took {s} s)", s = format!("{:.1}", ms as f64 / 1000.0)),
            None => tr("Synced with your computers").to_string(),
        };
        status_row(ui, t, Some((crate::icons::Icon::Check, t.accent)), &text);
    }
}

// ------------------------------------------------------------------------------- pairing, step by step

fn step(ui: &mut egui::Ui, t: &Tokens, of: &str, title: &str) {
    if !of.is_empty() {
        ui.label(RichText::new(tr(of)).size(11.5).color(t.text_dim));
    }
    ui.label(RichText::new(tr(title)).font(t.semibold(15.0)).color(t.text));
}

/// The Pair a Computer window (`dialog.pairComputer`): open for pairing and find the other computer, compare
/// the code, then choose what this computer takes from it. `after` and `errors` are what the window found when
/// it opened (pairings and failures before it are not its own); `close` closes it.
pub fn pair_dialog(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, after: &mut u64, errors: &mut u64, close: &mut bool) {
    if cfg!(target_arch = "wasm32") {
        hint(ui, t, "Syncing with other computers needs the desktop app.");
        return;
    }
    let ctx = ui.ctx().clone();
    let info = match app.session.execute("peer.info", &json!({})) {
        Ok(v) => v,
        Err(e) => {
            hint(ui, t, &e.to_string());
            return;
        }
    };
    let ours: Vec<Value> =
        info["pairing"].as_array().cloned().unwrap_or_default().into_iter().filter(|p| p["id"].as_u64().is_some_and(|id| id > *after)).collect();
    let try_again = |app: &mut LightcraftApp, after: &mut u64, errors: &mut u64, info: &Value, ours: &[Value]| {
        *after = ours.iter().filter_map(|p| p["id"].as_u64()).max().unwrap_or(*after);
        *errors = info["pairErrorCount"].as_u64().unwrap_or(0);
        ctx.data_mut(|d| d.remove::<String>(egui::Id::unique("computers-connecting")));
        run(app, &ctx, "peer.visible", json!({"on": true}));
    };
    // a code waiting for this owner comes first
    if let Some(p) = ours.iter().find(|p| p["waitingForYou"] == json!(true)) {
        step(ui, t, "Step 2 of 2", "Compare the codes");
        code_view(app, ui, t, &ctx, p);
        return;
    }
    if let Some(p) = ours.last() {
        let other = p["name"].as_str().unwrap_or_default();
        match p["outcome"].as_str() {
            None => {
                step(ui, t, "Step 2 of 2", "Compare the codes");
                status_row(ui, t, None, &tr_format!("Waiting for {other} to confirm…", other = other));
            }
            Some("paired") => {
                step(ui, t, "", &tr_format!("Paired with {other}", other = other));
                hint(ui, t, &tr_format!("The two computers can now sync this library. Choose what this computer takes from {other}:", other = other));
                paired_list(app, ui, t, &ctx, &info, p["fingerprint"].as_str());
                ui.add_space(6.0);
                if crate::button::Button::new("Done").kind(crate::button::Kind::Primary).widget("button:pairDone").show(ui).clicked() {
                    run(app, &ctx, "peer.visible", json!({"on": false}));
                    *close = true;
                }
            }
            Some(why) => {
                step(ui, t, "", "Not paired");
                status_row(ui, t, Some((crate::icons::Icon::Warning, t.caution)), why);
                if crate::button::Button::new("Try Again").kind(crate::button::Kind::Primary).widget("button:pairAgain").show(ui).clicked() {
                    try_again(app, after, errors, &info, &ours);
                }
            }
        }
        return;
    }
    if info["pairErrorCount"].as_u64().unwrap_or(0) > *errors {
        step(ui, t, "", "Not paired");
        let why = info["pairErrors"][0].as_str().unwrap_or_default().to_string();
        status_row(ui, t, Some((crate::icons::Icon::Warning, t.caution)), &why);
        if crate::button::Button::new("Try Again").kind(crate::button::Kind::Primary).widget("button:pairAgain").show(ui).clicked() {
            try_again(app, after, errors, &info, &ours);
        }
        return;
    }
    // ---- 1: find the other computer
    step(ui, t, "Step 1 of 2", "Find the other computer");
    if info["visible"] == json!(true) {
        let s = info["visibleFor"].as_u64().unwrap_or(0);
        hint(
            ui,
            t,
            &tr_format!(
                "This computer is open for pairing as “{name}” for another {m}:{s:02}.",
                name = info["name"].as_str().unwrap_or_default(),
                m = s / 60,
                s = s % 60
            ),
        );
    } else {
        hint(ui, t, "This computer is no longer open for pairing.");
        if crate::button::Button::new("Open Again").widget("button:pairReopen").show(ui).clicked() {
            run(app, &ctx, "peer.visible", json!({"on": true}));
        }
    }
    hint(ui, t, "On the other computer, choose Pair a Computer… too: each then sees the other below.");
    let nearby = info["nearby"].as_array().cloned().unwrap_or_default();
    let connecting = egui::Id::unique("computers-connecting");
    for (i, n) in nearby.iter().enumerate() {
        let shown = n["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("LightCraft computer");
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
            crate::icons::paint(ui.painter(), r, crate::icons::Icon::Monitor, t.icon);
            ui.label(RichText::new(shown).color(t.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::button::Button::new("Pair").kind(crate::button::Kind::Primary).widget(format!("button:pairNearby-{i}")).show(ui).clicked() {
                    run(app, &ctx, "peer.pair", json!({"instance": n["instance"], "wait": false}));
                    ui.data_mut(|d| d.insert_temp(connecting, shown.to_string()));
                }
            });
        });
    }
    if nearby.is_empty() {
        let text = if info["discovering"] == json!(true) {
            tr("Looking for computers on this network…")
        } else {
            tr("Network discovery is off here: type the other computer's address below.")
        };
        status_row(ui, t, (info["discovering"] != json!(true)).then_some((crate::icons::Icon::Info, t.icon)), text);
    }
    if let Some(name) = ui.data(|d| d.get_temp::<String>(connecting)) {
        status_row(ui, t, None, &tr_format!("Connecting to {name}…", name = name));
    }
    ui.separator();
    ui.label(RichText::new(tr("Not in the list?")).font(t.semibold(12.5)).color(t.text));
    let own = match (info["address"].as_str(), info["port"].as_u64()) {
        (Some(ip), Some(port)) => format!("{ip}:{port}"),
        _ => tr("not known").to_string(),
    };
    hint(ui, t, &tr_format!("Type the other computer's address and port (it shows its own here). This computer's is {own}.", own = own));
    let (key, mut address) = buffer(ui, "pairAddress", "");
    ui.horizontal(|ui| {
        crate::text_field::TextField::singleline("field:pairDialogAddress", &mut address).hint("192.168.1.20:52000").width(220.0).show(ui);
        if crate::button::Button::new("Pair").widget("button:pairDialogAddress").enabled(!address.trim().is_empty()).show(ui).clicked() {
            run(app, &ctx, "peer.pair", json!({"address": address.trim(), "wait": false}));
            ui.data_mut(|d| d.insert_temp(connecting, address.trim().to_string()));
        }
    });
    ui.data_mut(|d| d.insert_temp(key, address));
}
