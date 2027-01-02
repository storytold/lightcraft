use super::cull::cull_params;
use super::export::export_dialog_params;
use super::{Dialog, LightcraftApp, json};

/// Runs a command that creates an album and asks the Albums tree to open the folders down to it.
fn created_in(app: &mut LightcraftApp, command: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let r = app.run(command, params)?;
    app.ui.reveal_album = r.get("id").and_then(serde_json::Value::as_u64);
    Ok(r)
}

/// The albums an Album rule in smart album `editing` picks from, in the sidebar's order: the album
/// itself and any smart album that tests it (testing it back would loop) are blocked, with why.
pub(crate) fn album_entries(cat: &lightcraft_catalog::Catalog, editing: Option<u64>) -> Vec<crate::album_picker::AlbumEntry> {
    let editing = editing.map(lightcraft_catalog::AlbumId);
    crate::album_picker::entries_from(cat, |a| match editing {
        Some(e) if a.id == e => Some(crate::i18n::tr("This is the album you're editing").to_string()),
        Some(e) if cat.album_reaches(a.id, e) => Some(crate::i18n::tr("It tests this album, so testing it back would loop").to_string()),
        _ => None,
    })
}

/// Prompts that record the library they were asked in (`params.library`): what they name (a group, an imported
/// profile's id) can be something else in another library opened meanwhile, so they act on nothing there.
pub(crate) fn records_library(command: &str) -> bool {
    matches!(command, "preset.renameGroup" | "profile.renameGroup" | "profile.renameImported" | "profile.moveImported")
}

/// Whether a Rename Album or new smart album dialog was opened in a library other than the open one: albums are
/// numbered per library, so what it names is another album there. (An edited smart album stays open and says it itself:
/// `smart_album_conflict`.)
pub(crate) fn asked_in_another_library(app: &LightcraftApp, dlg: &Dialog) -> bool {
    let (Dialog::RenameAlbum { library, .. } | Dialog::SmartRules { original: None, library, .. }) = dlg else { return false };
    library.is_some_and(|asked| asked != app.session.library_generation())
}

/// The same for a one-line prompt whose command records its library ([`records_library`]).
pub(crate) fn prompted_in_another_library(app: &LightcraftApp, dlg: &Dialog) -> bool {
    let Dialog::TextPrompt { command, params, .. } = dlg else { return false };
    records_library(command) && params.get("library").is_some_and(|l| l.as_u64() != Some(app.session.library_generation()))
}

/// The name two labels would share if the label names dialog were saved as it is: it says so and stays open.
pub(crate) fn shared_label_name(app: &LightcraftApp, dlg: &Dialog) -> Option<String> {
    let Dialog::LabelNames { names, .. } = dlg else { return None };
    shared_name(app, names)
}

fn shared_name(app: &LightcraftApp, names: &[String]) -> Option<String> {
    let names = std::array::from_fn(|i| names.get(i).cloned().unwrap_or_default());
    lightcraft_engine::cmd::manage::shared_label_name(&app.session, &names)
}

/// Confirms a one-line prompt: the command it asks for, with the typed value in `key`.
fn confirm_text_prompt(
    app: &mut LightcraftApp,
    value: &str,
    command: &str,
    params: &serde_json::Value,
    key: &str,
) -> Result<serde_json::Value, String> {
    // Rename Folder opens with the folder's own name typed: confirming it unchanged renames nothing, as it always has
    // (the engine would refuse it as a name that "already exists"). A name with spaces at its ends is the same
    // folder when typed back as it is, so it is compared as typed as well as trimmed.
    let kept = command == "folder.rename"
        && params["path"].as_str().is_some_and(|path| {
            std::path::Path::new(path.trim_end_matches(['/', '\\']))
                .file_name()
                .is_some_and(|f| f.to_string_lossy() == value || f.to_string_lossy() == value.trim())
        });
    // Rename Group opens with the group's exact name the same way (preset groups and imported profile groups): one
    // with spaces at its ends, confirmed unchanged, would otherwise reach the engine trimmed, as a rename to another name
    let kept_group = (command == "preset.renameGroup" && params["name"].as_str() == Some(value))
        || (command == "profile.renameGroup" && params["group"].as_str() == Some(value));
    if kept || kept_group {
        return Ok(serde_json::Value::Null);
    }
    let mut p = params.clone();
    // Rename Group (and the profile prompts) record the library they were asked in: another one opened meanwhile
    // can have a group of that name, or an imported profile with that id
    if records_library(command)
        && let Some(map) = p.as_object_mut()
        && let Some(library) = map.remove("library")
        && library.as_u64() != Some(app.session.library_generation())
    {
        return Err(crate::i18n::tr(if command == "profile.moveImported" {
            "Another library was opened since you were asked: nothing was moved"
        } else {
            "Another library was opened since you were asked: nothing was renamed"
        })
        .to_string());
    }
    p[key] = json!(value.trim());
    let r = app.run(command, p)?;
    if command == "folder.create"
        && let Some(path) = r.get("path").and_then(serde_json::Value::as_str)
    {
        // the new folder has its row in Folders at once: bring it into view. It is not
        // chosen: that would empty the grid and drop the photos selected to move into it.
        let tree = app.caches.folder_tree(&app.session.catalog);
        if let Some(row) = crate::panels::left::folder_row_of(&tree, path) {
            app.ui.left_panel = true;
            app.ui.reveal_folder = Some(row.path.clone());
        }
    }
    Ok(r)
}

/// Keep the saved conditions the editor still shows when replacing the editable rule group.
fn edited_album_rules(
    catalog: &lightcraft_catalog::Catalog,
    id: lightcraft_catalog::AlbumId,
    rules: &lightcraft_catalog::RuleSet,
    cleared: crate::state::ClearedAlbumFilters,
) -> serde_json::Value {
    let mut criteria = json!({"ruleSet": rules});
    if cleared.missing {
        criteria["missing"] = serde_json::Value::Null;
    }
    if cleared.jpeg {
        criteria["jpegOnly"] = json!(false);
    }
    if cleared.kind {
        criteria["kind"] = serde_json::Value::Null;
    } else if let Some(kind) = catalog.album(id).and_then(|a| a.smart.as_ref()?.kind) {
        // The visible checkbox belongs to the editor. A plain automation
        // replacement can still drop a media kind by omitting it.
        criteria["kind"] = json!(kind);
    }
    criteria
}

/// Does what `dlg` asks for. An album dialog asked in another library, opened meanwhile (from the menu bar, an agent),
/// renames or saves nothing in this one.
pub fn confirm_dialog(app: &mut LightcraftApp, dlg: &Dialog) -> Result<serde_json::Value, String> {
    if !asked_in_another_library(app, dlg) {
        return confirm_here(app, dlg);
    }
    Err(crate::i18n::tr(if matches!(dlg, Dialog::RenameAlbum { .. }) {
        "Another library was opened since you were asked: nothing was renamed"
    } else {
        "Another library was opened while the dialog was up: nothing was done"
    })
    .to_string())
}

/// [`confirm_dialog`] in the library `dlg` was opened in.
fn confirm_here(app: &mut LightcraftApp, dlg: &Dialog) -> Result<serde_json::Value, String> {
    match dlg {
        Dialog::LightroomResult { first, .. } => {
            if let Some(first) = first {
                app.run("library.source", json!({"kind": "all"}))?;
                let mut filter = serde_json::to_value(lightcraft_catalog::Filter::default()).map_err(|e| e.to_string())?;
                // The filter command merges a patch; these defaults are omitted by serde.
                filter["only"] = json!([]);
                filter["labels"] = json!([]);
                filter["virtualCopy"] = serde_json::Value::Null;
                filter["unlabeled"] = json!(false);
                filter["flags"] = json!([]);
                filter["ruleSet"] = serde_json::Value::Null;
                app.run("library.filter", filter)?;
                app.run("library.select", json!({"ids": [first]}))?;
                app.ui.view = app.ui.grid();
            }
            Ok(serde_json::Value::Null)
        }
        Dialog::SamModel { then, objects, .. } => {
            let sam = &app.session.segmenter;
            let objects = super::wants_objects(sam, super::needed_for(then.as_ref(), *objects));
            if sam.ready(objects) {
                // installed: start what the user was doing
                if let Some((kind, op)) = then {
                    crate::panels::masking::begin_ai(app, kind, op)?;
                }
                return Ok(serde_json::Value::Null);
            }
            // (what the dialog showed: should the mirrors have changed since, the engine refuses. Refused or started, that
            // offer is over: nothing can be agreed to until the dialog has shown the next one)
            let bytes = app.ui.sam_offered.take();
            if bytes.is_none() && app.session.segmenter.downloadable() {
                return Err("the size of the download has not been shown yet: look at the offer first".into());
            }
            // (no offer and nowhere to download from: the engine says what to set)
            let r = app.run("segment.model.download", json!({"acknowledged": true, "sizeBytes": bytes.unwrap_or(0)}));
            if r.is_ok() {
                app.ui.sam_downloading = true;
            }
            r
        }
        Dialog::NewAlbum { name, folder, parent, include_selected, ids } => {
            // (the photos a map pin's Create Album… gave, else the selection when included)
            let mut params = json!({"name": name, "folder": folder, "addSelected": !folder && *include_selected, "parent": parent});
            if let Some(ids) = ids.as_ref().filter(|_| !folder) {
                params["ids"] = json!(ids);
            }
            created_in(app, "album.create", params)
        }
        Dialog::RenameAlbum { id, name, .. } => app.run("album.rename", json!({"id": id, "name": name})),
        Dialog::TextPrompt { value, command, params, key, .. } => confirm_text_prompt(app, value, command, params, key),
        Dialog::CaptureTime { mode, time, days, hours, minutes, zone, each } => app.run(
            "photo.setCaptureTime",
            match mode.as_str() {
                "set" => json!({"time": time, "each": each}),
                "shift" => json!({"shift": *days as i64 * 86_400 + *hours as i64 * 3600 + *minutes as i64 * 60}),
                _ => json!({"hours": zone}),
            },
        ),
        Dialog::LabelNames { names, save_as } => {
            if let Some(name) = shared_name(app, names) {
                return Err(crate::i18n::tr_format!("Two labels can't both be named “{name}”.", name = name));
            }
            let mut m = serde_json::Map::new();
            for (l, n) in lightcraft_catalog::ColorLabel::ALL.iter().zip(names) {
                m.insert(format!("{l:?}").to_lowercase(), if n.trim().is_empty() { serde_json::Value::Null } else { json!(n.trim()) });
            }
            let r = app.run("label.setNames", json!({"names": m}));
            if r.is_ok() && !save_as.trim().is_empty() {
                return app.run("label.saveSet", json!({"name": save_as.trim()}));
            }
            r
        }
        Dialog::Rename { template, start } => app.run("photo.rename", json!({"template": template, "start": start})),
        Dialog::RenameKeyword { from, to } => {
            let r = app.run("keyword.rename", json!({"from": from, "to": to}));
            if r.is_ok() {
                crate::panels::keyword_list::follow(app, from, to.trim());
            }
            r
        }
        Dialog::RenamePerson { from, to, merge } => app.run("faces.renamePerson", json!({"from": from, "to": to.trim(), "merge": merge})),
        Dialog::KeywordTag {
            editing,
            name,
            parent,
            inside,
            synonyms,
            include_on_export,
            export_containing,
            export_synonyms,
            person,
            add_to_selected,
            reveal,
        } => {
            let mut params = json!({
                "synonyms": synonyms.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>(),
                "includeOnExport": include_on_export,
                "exportContaining": export_containing,
                "exportSynonyms": export_synonyms,
                "person": person,
            });
            match editing {
                Some(keyword) => {
                    params["keyword"] = json!(keyword);
                    params["name"] = json!(name);
                    let r = app.run("keyword.edit", params);
                    if r.is_ok() {
                        let to = match keyword.rsplit_once('|') {
                            Some((parent, _)) => format!("{parent}|{}", name.trim()),
                            None => name.trim().to_string(),
                        };
                        crate::panels::keyword_list::follow(app, keyword, &to);
                    }
                    r
                }
                None => {
                    params["name"] = json!(name);
                    params["parent"] = if *inside { json!(parent) } else { serde_json::Value::Null };
                    params["addToSelected"] = json!(add_to_selected);
                    let r = app.run("keyword.create", params);
                    if *reveal && let Ok(made) = &r {
                        app.ui.reveal_keyword = made["keyword"].as_str().map(str::to_string);
                    }
                    r
                }
            }
        }
        Dialog::DeleteKeyword { keyword, .. } => app.run("keyword.delete", json!({"keyword": keyword})),
        Dialog::KeywordSet { replaces, name, slots, as_new } => {
            use lightcraft_catalog::keywords::same;
            let name = name.trim();
            if name.is_empty() {
                return Err(crate::i18n::tr("A keyword set needs a name").to_string());
            }
            if same(name, lightcraft_engine::cmd::keywords::RECENT) {
                return Err(crate::i18n::tr("Recent Keywords is built in: choose another name").to_string());
            }
            // the set it renames: none when saving as new, or when it was deleted meanwhile (then it is
            // saved anew rather than refused)
            let sets = &app.session.keyword_sets;
            let renames = replaces.as_deref().filter(|_| !as_new).filter(|old| sets.iter().any(|x| same(&x.name, old)));
            if sets.iter().any(|x| same(&x.name, name) && !renames.is_some_and(|old| same(&x.name, old))) {
                return Err(crate::i18n::tr_format!("There is a keyword set “{name}” already", name = name));
            }
            let mut params = json!({"name": name, "keywords": slots});
            match renames {
                Some(old) => params["replace"] = json!(old),
                None => params["new"] = json!(true),
            }
            app.run("keyword.saveSet", params)
        }
        Dialog::MoveKeyword { keyword, parent } => {
            let r = app.run("keyword.move", json!({"keyword": keyword, "parent": parent, "merge": true}));
            if r.is_ok() {
                let leaf = keyword.rsplit('|').next().unwrap_or(keyword);
                let to = parent.as_deref().map_or_else(|| leaf.to_string(), |p| format!("{p}|{leaf}"));
                crate::panels::keyword_list::follow(app, keyword, &to);
            }
            r
        }
        Dialog::MergeKeywords { from, into } => {
            let r = app.run("keyword.merge", json!({"from": from, "into": into}));
            if r.is_ok() {
                for f in from {
                    crate::panels::keyword_list::follow(app, f, into.trim());
                }
            }
            r
        }
        Dialog::AutoStack { gap } => app.run("stack.auto", json!({"gap": gap})),
        Dialog::DenoiseModel { info, accepted } => crate::panels::denoise::install(app, info, *accepted),
        Dialog::FaceModel { path, info, accepted } => crate::panels::faces::install(app, path, info, *accepted),
        Dialog::AllMetadata { .. } | Dialog::SystemInfo { .. } | Dialog::WhatsNew | Dialog::Welcome { .. } => Ok(serde_json::Value::Null),
        Dialog::ReportBug { opts, rows, logs } => crate::bug_report::create(app, opts, rows, logs),
        Dialog::Cull { reject_below, pick_best, stack_groups, burst_gap, similarity, reset_bursts } => {
            app.ui.cull_burst = Some((*burst_gap, *similarity));
            app.ui.cull_stack = *stack_groups;
            let mut p = cull_params(*reject_below, *pick_best, *burst_gap, *similarity);
            p["stackGroups"] = json!(stack_groups);
            p["resetBursts"] = json!(reset_bursts);
            app.run("photo.analyze", p)
        }
        Dialog::SmartRules { id, name, rules, parent, allow_matching, cleared, pending_edit, .. } => {
            // Automation can confirm before the next frame has drawn the warning.
            if let Some(message) = super::smart_album_conflict(app, dlg) {
                return Err(message.to_owned());
            }
            if let (Some(id), Some(applied)) = (*id, pending_edit)
                && applied.0 == *name
                && applied.1 == *rules
                && *cleared == Default::default()
                && !*allow_matching
            {
                // Retry the pending write without adding an undo step. The frame loop may already have saved it.
                app.session.persist().map_err(|e| e.to_string())?;
                return Ok(json!({"count": app.session.catalog.album_count(lightcraft_catalog::AlbumId(id))}));
            }
            let name = if name.trim().is_empty() { "Smart Album".to_string() } else { name.trim().to_string() };
            if let Some(id) = *id
                && super::no_match_album(app, Some(id)).is_some()
            {
                if *allow_matching {
                    // Patch the no-match flag without replacing the album's original filters.
                    return app.run("album.setRules", json!({"id": id, "name": name, "rules": {"onlyNone": false}}));
                }
                if app.session.catalog.album(lightcraft_catalog::AlbumId(id)).is_some_and(|a| a.name != name) {
                    app.run("album.rename", json!({"id": id, "name": name}))?;
                }
                return Ok(json!({"count": 0}));
            }
            // refused before anything changes (not even the name)
            if let Some(problem) = rules.check_for(&app.session.catalog, id.map(lightcraft_catalog::AlbumId)).first() {
                return Err(problem.to_string());
            }
            match id {
                // the name and the rules together: one undo step, both or neither
                Some(id) => {
                    let criteria = edited_album_rules(&app.session.catalog, lightcraft_catalog::AlbumId(*id), rules, *cleared);
                    app.run("album.setRules", json!({"id": id, "name": name, "replace": true, "rules": criteria}))
                }
                None => created_in(app, "album.createSmart", json!({"name": name, "rules": {"ruleSet": rules}, "parent": parent})),
            }
        }
        Dialog::NewSmartAlbum { name, parent } => {
            created_in(app, "album.createSmart", json!({"name": if name.trim().is_empty() { "Smart Album" } else { name }, "parent": parent}))
        }
        Dialog::CreatePreset { name, group, groups } => app.run(
            "preset.create",
            json!({
                "name": if name.trim().is_empty() { "My Preset" } else { name },
                "group": if group.trim().is_empty() { "User Presets" } else { group },
                "groups": groups,
            }),
        ),
        Dialog::ContactSheet { options } => app.run("app.contactSheet", json!(options)),
        Dialog::SlideshowExport { settings } => app.run("app.slideshowExport", json!(settings)),
        Dialog::Print => app.run("app.print", json!({})),
        Dialog::CopySettings { groups } => app.run("develop.copy", json!({"groups": groups})),
        Dialog::PasteSettings { groups } => app.run("develop.paste", json!({"groups": groups})),
        Dialog::Export { opts, full_size, resize, limit_kb, dir, photos, .. } => {
            let mut p = export_dialog_params(opts, *full_size, resize, *limit_kb);
            if let Some((library, photos)) = photos {
                if *library != app.session.library_generation() {
                    return Err(crate::i18n::tr("Another library was opened before the photos could be exported").to_string());
                }
                p["ids"] = json!(photos.iter().map(|id| id.0).collect::<Vec<_>>());
            }
            p["dir"] = json!(dir);
            p["background"] = json!(true);
            app.run("app.export", p)
        }
        Dialog::Merge { opts } => crate::merge::start_final(app, opts),
        Dialog::Import { opts } => crate::import::start(app, opts),
        // OK on the Immich dialog starts the import (the dialog stays open showing progress)
        #[cfg(not(target_arch = "wasm32"))]
        Dialog::Immich { opts } => crate::immich::start_import(app, opts),
        Dialog::ConfirmDelete { .. } => app.run("photo.delete", json!({})),
        Dialog::EmptyRecentlyDeleted { .. } if dlg.waits_for_path_copy() => Err(crate::i18n::tr("Waiting for clipboard access…").to_owned()),
        Dialog::EmptyRecentlyDeleted { ids, library, paths, .. } => {
            // another library opened, or photos trashed or restored meanwhile (an agent, a command):
            // the question no longer says what would be removed
            if *library != app.session.library_generation() {
                return Err(crate::i18n::tr("Another library was opened since you were asked: nothing was removed").to_string());
            }
            // Other photos can start or stop using a path while the trash ids stay the same: compare the
            // listed paths, not only their number.
            let (now, unused) = lightcraft_engine::cmd::library::recently_deleted_files(&app.session.catalog);
            let mut now: Vec<u64> = now.into_iter().map(|p| p.0).collect();
            let mut asked = ids.clone();
            now.sort_unstable();
            asked.sort_unstable();
            if now != asked || unused.as_slice() != &paths[..] {
                return Err(crate::i18n::tr(
                    "Recently Deleted changed since you were asked: nothing was removed. Choose Empty Recently Deleted again to see what it holds now.",
                )
                .to_string());
            }
            app.run("library.emptyRecentlyDeleted", json!({}))
        }
        Dialog::MovePhotos { ids, folder, dont_ask, library, .. } => {
            // another library opened meanwhile (from the menu bar, an agent): these numbers are
            // other photos there
            if *library != app.session.library_generation() {
                return Err(crate::i18n::tr("Another library was opened since the photos were dropped: nothing was moved").to_string());
            }
            let moved = crate::panels::left::move_photos(app, Some(ids), folder)?;
            // only a move that began turns the question off: one refused, or that found the photos there already,
            // leaves it as it was
            if *dont_ask && moved > 0 {
                app.ui.settings.ask_before_move = false;
            }
            Ok(json!({"moved": moved}))
        }
        Dialog::TrashFiles(ask) => crate::panels::trash_files::run(app, ask),
        // the catalog found: no file dialog; none: File ▸ Import Lightroom Catalog… asks for it
        Dialog::LightroomCatalog { catalog, .. } => {
            app.run("file.importLightroom", catalog.as_ref().map_or_else(|| json!({}), |c| json!({"path": c})))
        }
        d @ Dialog::LightroomDestination { .. } => crate::lightroom_destination::confirm(app, d),
        Dialog::LensDatabase { dir, mirrors } => {
            crate::lens_db::download(app, std::path::Path::new(dir), mirrors.clone()).map(|()| json!({"downloading": true}))
        }
        Dialog::SaveEffect { name, group, fields, amount, brush } => {
            crate::panels::mask_effects::save_confirm(app, name, group, fields, *amount, *brush)
        }
        Dialog::DeleteEffects { names } => app.run("mask.deleteEffect", json!({"names": names})),
        Dialog::DeleteProfileGroup { group, ids, library } => {
            if *library != app.session.library_generation() {
                return Err(crate::i18n::tr("Another library was opened since you were asked: nothing was deleted").to_string());
            }
            // profiles moved in or out of the group meanwhile (an agent): the question was about others
            let mut now: Vec<&str> = app
                .session
                .lut_profiles
                .iter()
                .filter(|x| x.group == *group)
                .map(|x| x.id.as_str())
                .chain(app.session.dcp_profiles.iter().filter(|x| x.group == *group).map(|x| x.id.as_str()))
                .collect();
            let mut asked: Vec<&str> = ids.iter().map(String::as_str).collect();
            now.sort_unstable();
            asked.sort_unstable();
            if now != asked {
                return Err(crate::i18n::tr("The group changed since you were asked: nothing was deleted").to_string());
            }
            app.run("profile.deleteGroup", json!({"group": group}))
        }
        Dialog::DeletePresetGroup { name, ids, library } => {
            if *library != app.session.library_generation() {
                return Err(crate::i18n::tr("Another library was opened since you were asked: nothing was deleted").to_string());
            }
            app.run("preset.deleteGroup", json!({"name": name, "expect": ids}))
        }
        Dialog::RemoveFolder { path, disk, .. } => app.run("library.removeFolder", json!({"path": path, "disk": disk})),
        d @ Dialog::SynchronizeFolder { .. } => crate::sync::confirm(app, d),
        Dialog::About
        | Dialog::Shortcuts
        | Dialog::Settings { .. }
        | Dialog::ManageEffects { .. }
        | Dialog::ViewOptions
        | Dialog::MergeResult { .. } => Ok(serde_json::Value::Null),
    }
}
