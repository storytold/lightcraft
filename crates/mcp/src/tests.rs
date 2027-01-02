use serde_json::{Value, json};

use crate::{Backend, Headless, PROTOCOL_VERSION, Server, call_tool, command_tool_name, tool_definitions};

/// An undated file takes its own date (#1216): give the fixture the date its folder template expects (noon UTC,
/// the same day in every time zone the tests run in).
fn file_dated_2026_01_14(path: &std::path::Path) {
    let noon = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_768_392_000);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(noon).unwrap();
}

fn server() -> Server {
    Server::new(Box::new(Headless::demo()))
}

fn rpc(s: &mut Server, id: u64, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
    let reply = s.handle_line(&line).expect("reply");
    let v: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(v["jsonrpc"], "2.0");
    assert_eq!(v["id"], id);
    v
}

#[test]
fn initialize_negotiates_version() {
    let mut s = server();
    let r = rpc(&mut s, 1, "initialize", json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
    assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(r["result"]["serverInfo"]["name"], "lightcraft");
    assert!(r["result"]["capabilities"]["tools"].is_object());
    let r = rpc(&mut s, 2, "initialize", json!({"protocolVersion": "1999-01-01"}));
    assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSION);
    assert!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert!(s.is_initialized());
}

#[test]
fn errors() {
    let mut s = server();
    let v: Value = serde_json::from_str(&s.handle_line("{not json").unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32700);
    assert_eq!(rpc(&mut s, 1, "nope", json!({}))["error"]["code"], -32601);
    assert_eq!(rpc(&mut s, 2, "tools/call", json!({}))["error"]["code"], -32602);
    assert!(s.handle_line("   ").is_none());
    // Unknown tools and failing commands are tool errors, not protocol errors.
    let r = rpc(&mut s, 3, "tools/call", json!({"name": "nope", "arguments": {}}));
    assert_eq!(r["result"]["isError"], true);
    let r = rpc(&mut s, 4, "tools/call", json!({"name": "command_run", "arguments": {"id": "no.such"}}));
    assert_eq!(r["result"]["isError"], true);
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("unknown command"));
}

/// The older helper names are not listed but still work, with their old argument names.
#[test]
fn unlisted_aliases_stay_callable() {
    let mut s = server();
    let call = |s: &mut Server, id: u64, name: &str, args: Value| rpc(s, id, "tools/call", json!({"name": name, "arguments": args}));
    let r = call(&mut s, 1, "run_command", json!({"command": "catalog.stats"}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let r = call(&mut s, 2, "list_commands", json!({"enabled_only": true}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let r = call(&mut s, 3, "run_command", json!({"command": "catalog.stats", "bogus": 1}));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = call(&mut s, 4, "run_command", json!({"command": "catalog.stats", "id": "catalog.stats"}));
    assert_eq!(r["error"]["code"], -32602, "{r}");
}

#[test]
fn tools_list_has_helpers_and_every_command() {
    let mut s = server();
    let r = rpc(&mut s, 1, "tools/list", json!({}));
    let tools = r["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in ["command_list", "command_run", "import", "set_develop", "render_photo", "export"] {
        assert!(names.contains(&n), "{n}");
    }
    // The older names stay callable but are not listed.
    for n in ["list_commands", "run_command", "inspect_ui"] {
        assert!(!names.contains(&n), "{n}");
    }
    // Headless: no UI tools.
    assert!(!names.contains(&"screenshot"));
    let hl = Headless::demo();
    for c in hl.session.commands() {
        assert!(!c.id.contains('_'), "command ids must not contain `_` ({})", c.id);
        let n = command_tool_name(c.id);
        assert!(names.contains(&n.as_str()), "{n}");
        assert!(n.len() <= 64 && n.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'), "{n}");
    }
    assert!(names.contains(&"cmd_app_export"));
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object");
    }
    // Compact mode keeps only the helpers.
    let mut s = Server::new(Box::new(Headless::demo())).with_command_tools(false);
    let r = rpc(&mut s, 1, "tools/list", json!({}));
    assert!(r["result"]["tools"].as_array().unwrap().iter().all(|t| !t["name"].as_str().unwrap().starts_with("cmd_")));
}

/// A backend whose first `engine.commands` call fails, as a `--connect` server does before the app runs.
struct LateApp {
    inner: Headless,
    failed_once: bool,
}

impl Backend for LateApp {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        if method == "engine.commands" && !self.failed_once {
            self.failed_once = true;
            return Err("not reachable".into());
        }
        self.inner.call(method, params)
    }
    fn has_ui(&self) -> bool {
        self.inner.has_ui()
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
}

/// #5041: a client that listed tools before the app was up is told when the command tools appear.
#[test]
fn command_tools_are_announced_once_the_app_is_reachable() {
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": PROTOCOL_VERSION}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "doc_inspect", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
    ];
    let input = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
    let mut out = Vec::new();
    let mut s = Server::new(Box::new(LateApp { inner: Headless::demo(), failed_once: false }));
    s.serve(std::io::Cursor::new(input.into_bytes()), &mut out).unwrap();
    let out: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let at = |pred: &dyn Fn(&Value) -> bool| out.iter().position(pred);
    let reply = |id: u64| at(&|m| m["id"] == id).unwrap();
    let changed: Vec<usize> = (0..out.len()).filter(|&i| out[i]["method"] == "notifications/tools/list_changed").collect();
    let cmd_count =
        |id: u64| out[reply(id)]["result"]["tools"].as_array().unwrap().iter().filter(|t| t["name"].as_str().unwrap().starts_with("cmd_")).count();

    assert_eq!(out[reply(1)]["result"]["capabilities"]["tools"]["listChanged"], true);
    assert_eq!(cmd_count(2), 0);
    assert_eq!(changed.len(), 1);
    assert!(reply(3) < changed[0] && changed[0] < reply(4));
    assert!(cmd_count(4) > cmd_count(2));
    assert!(out[reply(4)]["result"]["tools"].as_array().unwrap().len() > out[reply(2)]["result"]["tools"].as_array().unwrap().len());
}

#[test]
fn event_templates_cannot_start_a_move_on_an_older_desktop() {
    let mut b = Recorder(vec![]);
    let base = json!({"paths":["card/one.png"],"mode":"move","event":"Workshop"});
    for field in ["rename", "organize"] {
        let mut args = base.clone();
        args[field] = json!("{EVENT}-{name}");
        assert!(call_tool(&mut b, "cmd_library_import", &args).is_error);
    }
    assert!(!b.0.iter().any(|(m, _)| m == "engine.execute"), "a move that cannot expand the event must not start");
    assert!(!call_tool(&mut b, "cmd_library_import", &base).is_error, "an unused event has no effect");
    assert!(b.0.iter().any(|(m, _)| m == "engine.execute"));
}

#[test]
fn event_support_is_checked_per_folder_but_not_across_parts_of_a_file_name() {
    let mut b = Recorder(vec![]);
    let template = "{unfinished/{event}";
    let mut args = json!({"paths":["card/one.png"],"mode":"move","event":"Workshop","organize":template});
    assert!(call_tool(&mut b, "cmd_library_import", &args).is_error);
    assert!(!b.0.iter().any(|(m, _)| m == "engine.execute"));
    args["organize"] = json!("flat");
    args["rename"] = json!(template);
    assert!(!call_tool(&mut b, "cmd_library_import", &args).is_error);
    assert!(b.0.iter().any(|(m, p)| m == "engine.execute" && p["params"] == args));
}

#[test]
fn a_literal_event_can_still_be_used_with_an_older_desktop() {
    let mut b = Recorder(vec![]);
    let mut args = json!({
        "paths":["card/one.png"], "mode":"move", "organize":"{event}",
        "rename":"{event}-{name}", "event":"{event}"
    });
    assert!(!call_tool(&mut b, "cmd_library_import", &args).is_error);
    assert!(b.0.iter().any(|(m, p)| m == "engine.execute" && p["params"] == args));

    // The old engine would keep the uppercase spelling, changing the intended file name.
    b.0.clear();
    args["rename"] = json!("{EVENT}-{name}");
    assert!(call_tool(&mut b, "cmd_library_import", &args).is_error);
    assert!(!b.0.iter().any(|(m, _)| m == "engine.execute"));
}

/// The `import` helper passes the copy options through: a folder template files the copy.
#[test]
fn import_tool_copies_with_a_folder_template() {
    let base = std::env::temp_dir().join(format!("lc-mcp-import-tpl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&src).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[20, 3, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("a.png"), png).unwrap();
    file_dated_2026_01_14(&src.join("a.png"));
    let mut b = Headless::demo();
    b.session.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    let backup = base.join("backup");
    let args = json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "{date:%Y}/{date:%Y%m%d}",
                      "backup": backup.to_string_lossy(), "rename":"{event}-{name}", "event":"Workshop"});
    let r = call_tool(&mut b, "import", &args);
    assert!(!r.is_error, "{r:?}");
    assert!(dest.join("2026").join("20260114").join("Workshop-a.png").is_file());
    assert!(backup.join("2026").join("20260114").join("Workshop-a.png").is_file(), "the backup mirrors the destination");
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #93: `render_photo`, `ui.render` and `app.export` with an exact `path` must not replace
/// a photo's original.
#[test]
fn path_writes_never_replace_an_original() {
    let base = std::env::temp_dir().join(format!("lc-mcp-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 30, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    let orig = base.join("a.png");
    std::fs::write(&orig, &png).unwrap();
    let mut b = Headless::demo();
    let r = call_tool(&mut b, "import", &json!({"paths": [orig.to_string_lossy()]}));
    assert!(!r.is_error, "{r:?}");
    let id = b.session.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id.0;
    let path = orig.to_string_lossy().to_string();
    let r = call_tool(&mut b, "render_photo", &json!({"id": id, "path": path}));
    assert!(r.is_error, "{r:?}");
    assert!(b.call("ui.render", json!({"id": id, "path": path})).unwrap_err().contains("original"));
    let e = b.call("app.export", json!({"ids": [id], "path": path})).unwrap_err();
    assert!(e.contains("never writes over an original"), "{e}");
    assert_eq!(std::fs::read(&orig).unwrap(), png, "the original is untouched");
    // another path still works
    let r = call_tool(&mut b, "render_photo", &json!({"id": id, "path": base.join("render.png").to_string_lossy()}));
    assert!(!r.is_error, "{r:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// An `id` that can't be a photo's renders and saves nothing: not the active photo in its place.
#[test]
fn a_render_of_an_invalid_id_writes_nothing() {
    let mut b = Headless::demo();
    let id = b.session.catalog.photos().next().unwrap().id;
    b.session.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let base = std::env::temp_dir().join(format!("lc-mcp-render-invalid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    for tool in ["render_photo", "render_preview"] {
        for bad in [json!(-1), json!("3"), json!(1.5)] {
            let out = base.join(format!("{tool}.png"));
            let r = call_tool(&mut b, tool, &json!({"id": bad, "path": out.to_string_lossy()}));
            assert!(r.is_error && format!("{:?}", r.content).contains("`id` must be"), "{tool} {bad}: {r:?}");
            assert!(!out.exists(), "{tool} {bad}: nothing is saved");
        }
    }
    let out = base.join("ok.png");
    let r = call_tool(&mut b, "render_photo", &json!({"id": id.0, "path": out.to_string_lossy()}));
    assert!(!r.is_error && out.exists(), "the photo itself is rendered: {r:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #181: a misspelled or unreadable `app.export` param is an error through the headless
/// backend (what `lightcraft-cli run` and the MCP `export` tool use), not a silent default.
#[test]
fn export_refuses_unknown_params_and_bad_values() {
    let mut b = Headless::demo();
    let out = "/nonexistent-lc-test/x.jpg";
    let e = b.call("app.export", json!({"path": out, "longEdgee": 400})).unwrap_err();
    assert!(e.contains("unknown parameter `longEdgee` (did you mean `longEdge`?)"), "{e}");
    let e = b.call("app.export", json!({"path": out, "longEdge": "banana"})).unwrap_err();
    assert!(e.contains("`longEdge` must be a number"), "{e}");
    let e = b.call("app.export", json!({"path": out, "watermark": {"text": "x", "size": 3}})).unwrap_err();
    assert!(e.contains("`watermark.size` must be a number 0.005..0.5"), "{e}");
    // `export` tool and preset expansion go through the same check
    let r = call_tool(&mut b, "export", &json!({"path": out, "quality": 101}));
    assert!(r.is_error, "{r:?}");
    let e = b.session.execute("export.savePreset", &json!({"name": "Typo", "params": {"qualty": 5}})).unwrap_err().to_string();
    assert!(e.contains("did you mean `quality`"), "{e}");
}

/// Review of #1966: a `path` whose extension names no format exports PNG through the headless
/// backend, so its `bitDepth` is checked against PNG's, not let through to an 8-bit file.
#[test]
fn export_checks_the_depth_of_the_format_a_bare_path_gets() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-bare-path-depth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    for name in ["output", "output.xyz"] {
        let e = b.call("app.export", json!({"path": base.join(name).to_string_lossy(), "longEdge": 32, "bitDepth": 10})).unwrap_err();
        assert!(e.contains("`bitDepth` must be 8 or 16 for png"), "{name}: {e}");
    }
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "nothing written");
    // the format such a path gets is still PNG, and 16 bits is one of its depths
    b.call("app.export", json!({"path": base.join("output").to_string_lossy(), "longEdge": 32, "bitDepth": 16})).unwrap();
    let written = std::fs::read_dir(&base).unwrap().next().unwrap().unwrap().path();
    let bytes = std::fs::read(&written).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "{written:?} is a PNG");
    assert_eq!(bytes[24], 16, "{written:?} is 16-bit");
    let _ = std::fs::remove_dir_all(&base);
}

/// Review of #1966: a preset's `bitDepth` is judged against the format this backend writes, PNG
/// for a `path` that names none, so a 16-bit preset without `format` writes a 16-bit PNG.
#[test]
fn a_preset_depth_is_judged_against_the_format_written() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-preset-depth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    b.session.export_presets.push(lightcraft_engine::export::ExportPreset { name: "Deep".into(), params: json!({"bitDepth": 16}) });
    b.call("app.export", json!({"preset": "Deep", "path": base.join("output").to_string_lossy(), "longEdge": 32})).unwrap();
    let bytes = std::fs::read(base.join("output")).unwrap();
    assert!(bytes.starts_with(b"\x89PNG") && bytes[24] == 16, "a 16-bit PNG: {:?}", bytes.get(..25));
    let _ = std::fs::remove_dir_all(&base);
}

/// A preset's saved policy applies to explicit paths as well as directory exports.
#[test]
fn export_presets_apply_their_conflict_policy_to_paths_and_folders() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-preset-conflict-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    for exact in [false, true] {
        for policy in ["unique", "skip", "overwrite"] {
            let folder = base.join(format!("{exact}-{policy}"));
            std::fs::create_dir_all(&folder).unwrap();
            let target = folder.join("chosen.png");
            std::fs::write(&target, b"previous export").unwrap();
            b.session
                .execute(
                    "export.savePreset",
                    &json!({
                        "name": "Collision",
                        "params": {"format": "png", "longEdge": 32, "naming": "chosen", "conflict": policy}
                    }),
                )
                .unwrap();
            let mut params = json!({"preset": "Collision"});
            if exact {
                params["path"] = json!(target.to_string_lossy());
            } else {
                params["dir"] = json!(folder.to_string_lossy());
            }
            let reply = call_tool(&mut b, "export", &params);
            assert!(!reply.is_error, "{reply:?}");
            let result = reply.structured.unwrap();
            // (compared as a path: on Windows it can mix `/` and `\`)
            let reported = |key: &str| result["files"][0][key].as_str().map(std::path::Path::new);
            if policy == "skip" {
                assert_eq!(reported("skipped"), Some(target.as_path()));
                assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
            } else {
                let expected = if policy == "unique" { folder.join("chosen-2.png") } else { target.clone() };
                assert_eq!(reported("path"), Some(expected.as_path()));
                assert!(std::fs::read(expected).unwrap().starts_with(b"\x89PNG"));
            }
            if policy != "overwrite" {
                assert_eq!(std::fs::read(&target).unwrap(), b"previous export");
            }
        }
    }
    let _ = std::fs::remove_dir_all(base);
}

/// Every option the `export` tool advertises reaches `app.export` (they were accepted, then dropped).
#[test]
fn export_tool_forwards_its_advertised_options() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-export-fwd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let r = call_tool(&mut b, "export", &json!({"dir": base.to_string_lossy(), "subfolder": "sub", "longEdge": 64, "format": "png"}));
    assert!(!r.is_error, "{r:?}");
    let files: Vec<_> = std::fs::read_dir(base.join("sub")).unwrap().collect();
    assert_eq!(files.len(), 1, "written into the subfolder");
    let _ = std::fs::remove_dir_all(&base);
}

/// Every argument the `export` tool lists, not only the ones a test happens to name, is passed on
/// to `app.export`: the JPEG XL options were listed and dropped, and the export reported success.
#[test]
fn export_tool_forwards_every_argument_it_lists() {
    let tools = crate::tools::helper_tools(false);
    let export = tools.iter().find(|t| t["name"] == "export").unwrap();
    // `id` selects the photo first and is not an export param
    let keys: Vec<&String> = export["inputSchema"]["properties"].as_object().unwrap().keys().filter(|k| *k != "id").collect();
    let args: serde_json::Map<String, Value> = keys.iter().map(|k| ((*k).clone(), json!(format!("value of {k}")))).collect();
    let mut b = Recorder(vec![]);
    let r = call_tool(&mut b, "export", &Value::Object(args.clone()));
    assert!(!r.is_error, "{r:?}");
    let sent = b.0.iter().find(|(_, p)| p["command"] == "app.export").map(|(_, p)| &p["params"]).expect("app.export ran");
    let dropped: Vec<&String> = keys.iter().copied().filter(|k| sent.get(k.as_str()) != args.get(k.as_str())).collect();
    assert!(dropped.is_empty(), "listed by the export tool but not passed on: {dropped:?}");
}

/// The export names the photo it was asked for by itself: a selection changed meanwhile doesn't turn it into one of
/// another photo. A list given beside `id` stays the list.
#[test]
fn an_export_of_one_photo_names_it() {
    let cases = [
        (json!({"id": 7}), json!([7])),
        (json!({"id": 7, "ids": null}), json!([7])),
        (json!({"id": 7, "ids": [8, 9]}), json!([8, 9])),
        (json!({}), Value::Null),
    ];
    for (args, ids) in cases {
        let mut b = Recorder(vec![]);
        let mut call = json!({"path": "/x.jpg"});
        call.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
        assert!(!call_tool(&mut b, "export", &call).is_error);
        let sent = b.0.iter().find(|(_, p)| p["command"] == "app.export").map(|(_, p)| &p["params"]).expect("app.export ran");
        assert_eq!(sent["ids"], ids, "{call}");
    }
}

/// An empty list of photos exports none: not the photo given as `id` beside it, nor the selected one, whichever way the
/// export is called.
#[test]
fn an_export_of_an_empty_list_writes_nothing() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-export-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let ids: Vec<u64> = b.session.catalog.photos().map(|p| p.id.0).take(2).collect();
    b.session.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    for id in [None, Some(ids[1])] {
        let mut params = json!({"ids": [], "dir": base.to_string_lossy(), "longEdge": 32, "format": "png"});
        if let Some(id) = id {
            params["id"] = json!(id);
        }
        for (tool, args) in
            [("export", params.clone()), ("cmd_app_export", params.clone()), ("command_run", json!({"id": "app.export", "params": params}))]
        {
            let r = call_tool(&mut b, tool, &args);
            assert!(r.is_error && format!("{:?}", r.content).contains("`ids` is empty"), "{tool} {args}: {r:?}");
            assert!(!base.exists(), "{tool} {args}: nothing is written");
        }
        assert_eq!(b.session.selected().iter().map(|id| id.0).collect::<Vec<_>>(), [ids[0]], "the selection stays");
    }
}

/// Undo takes away the copies that are selected: an export of the selection doesn't write the active photo in their place.
#[test]
fn an_export_of_undone_copies_writes_nothing() {
    let mut session = lightcraft_engine::Session::with_demo();
    let original = session.active().unwrap().0;
    let copies = [(); 2].map(|()| session.execute("photo.virtualCopy", &json!({"ids": [original]})).unwrap()["ids"][0].clone());
    session.execute("library.select", &json!({"ids": copies, "active": original})).unwrap();
    for _ in &copies {
        session.execute("edit.undo", &json!({})).unwrap();
    }
    let (active, there) = (session.active().map(|id| id.0), session.selected());
    assert!(active == Some(original) && there.is_empty(), "the copies are still selected: {active:?} {there:?}");
    let out = std::env::temp_dir().join(format!("lc-mcp-undone-copies-{}.png", std::process::id()));
    let r = call_tool(&mut Headless::new(session), "export", &json!({"path": out.to_string_lossy(), "longEdge": 32}));
    assert!(r.is_error && !out.exists(), "{r:?}");
}

/// An `id` that can't be a photo's exports nothing: not the selected photo in its place.
#[test]
fn an_export_of_an_invalid_id_writes_nothing() {
    let mut b = Headless::demo();
    let base = std::env::temp_dir().join(format!("lc-mcp-export-invalid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let id = b.session.catalog.photos().next().unwrap().id;
    b.session.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let export = |b: &mut Headless, id: Value| {
        let args = json!({"id": id, "dir": base.to_string_lossy(), "longEdge": 32, "format": "png"});
        call_tool(b, "export", &args)
    };
    let r = export(&mut b, json!(-1));
    assert!(r.is_error && format!("{:?}", r.content).contains("`id` must be"), "{r:?}");
    assert!(!base.exists(), "nothing is written");
    assert_eq!(b.session.selected(), [id], "the selection stays");
    let r = export(&mut b, json!(id.0));
    assert!(!r.is_error && base.exists(), "the photo itself is exported: {r:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #236: `app.export {addToPhotos, photosAlbum}` through the headless backend (the MCP
/// `export` tool, `lightcraft-cli run`): the files written go to Photos and the result says how
/// it went; where Photos isn't (not macOS), it is refused before anything is written. A fake
/// runner replaces the real one first: tests never start osascript or Photos.
#[test]
fn export_adds_to_apple_photos_where_there_is_photos() {
    use std::sync::{Arc, Mutex};
    let mut b = Headless::demo();
    let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let c = calls.clone();
    b.session.apple_photos = Some(Arc::new(move |args: &[String], _| {
        c.lock().unwrap().push(args.to_vec());
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID-1/L0/001\n".into(), stderr: String::new() })
    }));
    let base = std::env::temp_dir().join(format!("lc-mcp-export-photos-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let r = call_tool(&mut b, "export", &json!({"dir": base.to_string_lossy(), "longEdge": 32, "addToPhotos": true, "photosAlbum": "From \"MCP\""}));
    if cfg!(target_os = "macos") {
        assert!(!r.is_error, "{r:?}");
        let out = r.structured.unwrap();
        assert_eq!(out["applePhotos"]["imported"], 1, "{out}");
        assert_eq!(out["applePhotos"]["album"], "From \"MCP\"");
        let written = out["files"][0]["path"].as_str().unwrap().to_string();
        let args = calls.lock().unwrap().clone();
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].last(), Some(&written));
    } else {
        assert!(r.is_error, "{r:?}");
        assert!(format!("{:?}", r.content).contains("only available on macOS"), "{r:?}");
        assert!(!base.exists(), "nothing written");
        assert!(calls.lock().unwrap().is_empty());
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// Review of #236: a one-shot process (`lightcraft-cli run`, an MCP server reaching EOF) must not
/// end in the middle of an Apple Photos import, abandoning osascript and the result. The test runs
/// itself as a child process (`LC_PHOTOS_CHILD`): the child adds a file with a fake runner that
/// takes a while and then leaves a marker, prints the reply and ends as the CLI does (dropping
/// its backend). The parent checks the import had finished: by default the call waited for
/// Photos, and with `wait: false` the backend waited before the process ended. Never osascript:
/// the child's session has no file-system hooks and only the fake runner.
#[test]
fn a_one_shot_process_never_ends_during_a_photos_import() {
    use std::sync::Arc;
    use std::time::Duration;
    if let (Ok(dir), Ok(mode)) = (std::env::var("LC_PHOTOS_CHILD"), std::env::var("LC_PHOTOS_CHILD_MODE")) {
        let dir = std::path::PathBuf::from(dir);
        let file = dir.join("a.jpg");
        let marker = dir.join("imported");
        let mut h = Headless::new(lightcraft_engine::Session::with_demo());
        h.session.apple_photos = Some(Arc::new(move |args: &[String], _| {
            std::thread::sleep(Duration::from_millis(400));
            std::fs::write(&marker, args.last().cloned().unwrap_or_default()).unwrap();
            Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID-1\n".into(), stderr: String::new() })
        }));
        let mut p = json!({"paths": [file.to_string_lossy()]});
        if mode == "nowait" {
            p["wait"] = json!(false);
        }
        let r = h.call("engine.execute", json!({"command": "export.addToPhotos", "params": p})).unwrap();
        println!("CHILD-REPLY {r}");
        drop(h); // what lightcraft-cli does before it exits
        return;
    }
    let _serial = crate::serial_sockets_and_children();
    for mode in ["default", "nowait"] {
        let dir = std::env::temp_dir().join(format!("lc-mcp-photos-child-{mode}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), b"jpeg").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::a_one_shot_process_never_ends_during_a_photos_import", "--nocapture", "--test-threads=1"])
            .env("LC_PHOTOS_CHILD", &dir)
            .env("LC_PHOTOS_CHILD_MODE", mode)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{mode}: {stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        let reply: Value = stdout
            .lines()
            .find_map(|l| l.split_once("CHILD-REPLY ").map(|(_, j)| serde_json::from_str(j).unwrap()))
            .unwrap_or_else(|| panic!("{mode}: no reply in {stdout}"));
        let marker = std::fs::read_to_string(dir.join("imported")).unwrap_or_else(|_| panic!("{mode}: the process ended before the import did"));
        assert!(marker.ends_with("a.jpg"), "{marker}");
        if mode == "default" {
            assert_eq!((reply["running"].as_bool(), reply["imported"].as_u64()), (Some(false), Some(1)), "waited: {reply}");
        } else {
            assert_eq!(reply["running"], true, "{reply}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The `import` helper moves: renamed into the folder template, the source removed.
#[test]
fn import_tool_moves_with_a_folder_template() {
    let base = std::env::temp_dir().join(format!("lc-mcp-import-move-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&src).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[21, 3, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("sample.png"), png).unwrap();
    file_dated_2026_01_14(&src.join("sample.png"));
    let mut b = Headless::demo();
    b.session.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    let args = json!({"paths": [src.to_string_lossy()], "mode": "move", "destination": dest.to_string_lossy(),
        "organize": "{date:%Y}/{date:%Y%m%d}", "rename": "{date:%Y%m%d}_{seq:3}"});
    let r = call_tool(&mut b, "import", &args);
    assert!(!r.is_error, "{r:?}");
    assert!(dest.join("2026").join("20260114").join("20260114_001.png").is_file());
    assert!(!src.join("sample.png").exists(), "moved");
    let _ = std::fs::remove_dir_all(&base);
}

/// Clients send the untyped arguments of a `cmd_*` tool as strings (`{"id": "11"}`); the command
/// still gets numbers, lists and objects, and text keys keep their text (an album named `2008`).
#[test]
fn command_tools_accept_stringified_arguments() {
    let mut b = Headless::demo();
    let r = call_tool(&mut b, "cmd_album_create", &json!({"name": "2008"}));
    assert!(!r.is_error, "{r:?}");
    let album = r.structured.as_ref().and_then(|v| v["id"].as_u64()).expect("album id");
    assert!(b.session.catalog.albums().any(|a| a.name == "2008"), "the name stays text");
    let r = call_tool(&mut b, "cmd_album_create", &json!({"name": "[2026]"}));
    assert!(!r.is_error, "{r:?}");
    assert!(b.session.catalog.albums().any(|a| a.name == "[2026]"), "text that parses as a list stays text");
    let photos: Vec<u64> = b.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let r = call_tool(&mut b, "cmd_album_addPhotos", &json!({"id": album.to_string(), "ids": json!(photos).to_string()}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(r.structured.as_ref().map(|v| v["added"].clone()), Some(json!(2)));
    let r = call_tool(&mut b, "cmd_catalog_query", &json!({"filter": json!({"album": album}).to_string(), "limit": "1"}));
    assert!(!r.is_error, "{r:?}");
    let v = r.structured.expect("query result");
    assert_eq!(v["total"], 2, "the filter object reached the command: {v}");
    assert_eq!(v["photos"].as_array().map(Vec::len), Some(1), "the limit number reached the command: {v}");
    // a slideshow text overlay is an object and its removal an index, though their keys name text
    let texts = |b: &mut Headless| b.session.slide_overlays.texts.len();
    let before = texts(&mut b);
    let r = call_tool(&mut b, "cmd_slideshow_overlays", &json!({"addText": "{}"}));
    assert!(!r.is_error, "the stringified empty overlay (vangel76 on #4677): {r:?}");
    assert_eq!(texts(&mut b), before + 1);
    let r = call_tool(&mut b, "cmd_slideshow_overlays", &json!({"removeText": before.to_string()}));
    assert!(!r.is_error, "the stringified index: {r:?}");
    assert_eq!(texts(&mut b), before);
}

/// Text keys outside the first lists (`text`, `date`, `to`) keep numeric-looking text too: a year
/// search and a keyword named `2026` work as they did before the arguments were repaired.
#[test]
fn command_tools_keep_numeric_text_for_text_keys() {
    let mut b = Headless::demo();
    let r = call_tool(&mut b, "cmd_library_filter", &json!({"text": "2008"}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.session.filter.text, "2008", "the search text stays text");
    let r = call_tool(&mut b, "cmd_library_filter", &json!({"date": "2024"}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.session.filter.date.as_deref(), Some("2024"));
    let r = call_tool(&mut b, "cmd_library_filter", &json!({"dateTo": "2026"}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.session.filter.date_to.as_deref(), Some("2026"), "a year prefix stays text");
    let r = call_tool(&mut b, "cmd_keyword_create", &json!({"name": "Trip"}));
    assert!(!r.is_error, "{r:?}");
    let r = call_tool(&mut b, "cmd_keyword_rename", &json!({"from": "Trip", "to": "2026"}));
    assert!(!r.is_error, "{r:?}");
    assert!(b.session.catalog.has_keyword("2026"), "the new name stays text");
    assert!(!b.session.catalog.has_keyword("Trip"));
}

/// `keywords` (a list in the prose of `keyword.delete` / `keyword.move`) and the `to` / `from` that
/// are an index or a photo id (`mask.move`, `library.buildPreviews`) still decode, though text elsewhere.
#[test]
fn command_tools_decode_lists_and_numbers_under_text_keys() {
    let mut b = Headless::demo();
    for k in ["Aa", "Bb"] {
        let r = call_tool(&mut b, "cmd_keyword_create", &json!({"name": k}));
        assert!(!r.is_error, "{r:?}");
    }
    let r = call_tool(&mut b, "cmd_keyword_delete", &json!({"keywords": "[\"Aa\", \"Bb\"]"}));
    assert!(!r.is_error, "{r:?}");
    assert!(!b.session.catalog.has_keyword("Aa") && !b.session.catalog.has_keyword("Bb"));
    let (_tools, _) = crate::tool_definitions(&mut b, true);
    let doc = |name: &str| crate::command_params::doc_of(name).unwrap_or_default();
    let fixed = crate::command_params::repair_args(&json!({"to": "0"}), &doc("cmd_mask_move"));
    assert_eq!(fixed, json!({"to": 0}), "the mask index reaches `mask.move` as a number");
    let fixed = crate::command_params::repair_args(&json!({"from": "7"}), &doc("cmd_library_buildPreviews"));
    assert_eq!(fixed, json!({"from": 7}), "the photo id reaches `library.buildPreviews` as a number");
}

/// Each generated tool lists the keys its params doc names, typed where the doc is certain.
#[test]
fn command_tool_schemas_list_documented_keys() {
    let mut b = Headless::demo();
    let (tools, _) = crate::tool_definitions(&mut b, true);
    let schema = |name: &str| tools.iter().find(|t| t["name"] == name).map(|t| t["inputSchema"].clone()).unwrap();
    let s = schema("cmd_album_create");
    assert_eq!(s["properties"]["name"]["type"], "string");
    assert_eq!(s["properties"]["folder"]["type"], "boolean");
    assert!(s["properties"]["parent"].is_object());
    assert_eq!(s["additionalProperties"], true);
    assert!(schema("cmd_album_addPhotos")["properties"]["id"].is_object());
    let export = schema("cmd_app_export");
    for k in ["longEdge", "shortEdge", "width", "height", "megapixels", "percent", "hdr"] {
        assert!(export["properties"][k].is_object(), "app.export lists `{k}`: {export}");
    }
    assert_eq!(export["properties"]["photosAlbum"]["type"], "string");
}

/// A running app with one command, `test.lazyDoc` (named for this test only, so no other test has
/// put its doc in the server's cache): it records each call and lists that command.
struct OneCommand(Vec<(String, Value)>);

impl Backend for OneCommand {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.0.push((method.to_string(), params));
        Ok(match method {
            "engine.commands" => json!([{"id": "test.lazyDoc", "label": "Lazy Doc", "params": "{album?: name | null, limit?}"}]),
            _ => json!({}),
        })
    }
    fn has_ui(&self) -> bool {
        true
    }
    fn describe(&self) -> String {
        "one command".into()
    }
}

/// The repair reads each command's doc even when the client never asked for `tools/list`: the
/// server asks for the commands first, then `album: "2008"` (a name, says the doc) stays text while
/// the undocumented `limit: "5"` becomes a number. Without the lookup the album would be 2008.
#[test]
fn command_tools_repair_without_a_tool_list() {
    let mut b = OneCommand(vec![]);
    let r = call_tool(&mut b, "cmd_test_lazyDoc", &json!({"album": "2008", "limit": "5"}));
    assert!(!r.is_error, "{r:?}");
    let methods: Vec<&str> = b.0.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["engine.commands", "engine.execute"]);
    assert_eq!(b.0[1].1, json!({"command": "test.lazyDoc", "params": {"album": "2008", "limit": 5}}));
    // the doc is kept: the next call doesn't ask again
    let r = call_tool(&mut b, "cmd_test_lazyDoc", &json!({"album": "null"}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.0.len(), 3);
    assert_eq!(b.0[2].1, json!({"command": "test.lazyDoc", "params": {"album": null}}), "the doc offers null");
}

#[test]
fn command_tools_run_commands() {
    let mut b = Headless::demo();
    let first = b.session.visible_cloned()[0];
    let r = call_tool(&mut b, "cmd_library_select", &json!({"ids": [first.0]}));
    assert!(!r.is_error, "{r:?}");
    let r = call_tool(&mut b, "cmd_photo_rate", &json!({"rating": 4}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.session.catalog.photo(first).unwrap().rating, 4);
    let r = call_tool(&mut b, "cmd_edit_undo", &json!({}));
    assert!(!r.is_error);
    assert_eq!(b.session.catalog.photo(first).unwrap().rating, 0);
}

#[test]
fn command_tool_hints_follow_read_only() {
    let mut b = Headless::demo();
    let (tools, _) = tool_definitions(&mut b, true);
    let hints = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("missing {name}"))["annotations"].clone();
    let read = hints(&command_tool_name("catalog.query"));
    assert_eq!((&read["readOnlyHint"], &read["destructiveHint"]), (&json!(true), &json!(false)));
    // not journaled, but it changes state: still an edit
    let write = hints(&command_tool_name("print.template.delete"));
    assert_eq!((&write["readOnlyHint"], &write["destructiveHint"]), (&json!(false), &json!(true)));
}

#[test]
fn set_develop_values_and_settings() {
    let mut b = Headless::demo();
    let first = b.session.visible_cloned()[0];
    let r = call_tool(&mut b, "set_develop", &json!({"id": first.0, "values": {"light.exposure": 1.25}}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(r.structured.as_ref().unwrap()["controls"][0]["value"], 1.25);
    assert_eq!(b.session.develop_of(first).unwrap().light.exposure, 1.25);
    let r = call_tool(&mut b, "set_develop", &json!({"settings": {"light": {"contrast": 30.0}}}));
    assert!(!r.is_error, "{r:?}");
    let d = b.session.develop_of(first).unwrap();
    assert_eq!((d.light.exposure, d.light.contrast), (1.25, 30.0));
    assert!(call_tool(&mut b, "set_develop", &json!({})).is_error);
    assert!(call_tool(&mut b, "set_develop", &json!({"values": {"no.such": 1}})).is_error);
}

#[test]
fn crop_needs_a_rect_angle_or_reset() {
    let mut b = Headless::demo();
    let first = b.session.visible_cloned()[0];
    // A guessed parameter must not succeed silently.
    let r = call_tool(&mut b, "crop", &json!({"id": first.0, "aspect": "1:1"}));
    assert!(r.is_error, "{r:?}");
    assert!(call_tool(&mut b, "crop", &json!({"id": first.0, "reset": false})).is_error);
    assert!(!call_tool(&mut b, "crop", &json!({"id": first.0, "rect": [0.1, 0.0, 0.9, 1.0]})).is_error);
    assert!(!call_tool(&mut b, "crop", &json!({"id": first.0, "reset": true})).is_error);
}

#[test]
fn ui_tools_need_the_app() {
    let mut b = Headless::demo();
    let r = call_tool(&mut b, "screenshot", &json!({}));
    assert!(r.is_error);
    assert!(r.content[0]["text"].as_str().unwrap().contains("--connect"));
}

#[test]
fn resources() {
    let mut s = server();
    let r = rpc(&mut s, 1, "resources/list", json!({}));
    let list = r["result"]["resources"].as_array().unwrap();
    assert_eq!(list.len(), 7);
    for (i, res) in list.iter().enumerate() {
        let uri = res["uri"].as_str().unwrap();
        let r = rpc(&mut s, 10 + i as u64, "resources/read", json!({"uri": uri}));
        let text = r["result"]["contents"][0]["text"].as_str().unwrap_or_else(|| panic!("{uri}: {r}"));
        serde_json::from_str::<Value>(text).unwrap();
    }
    assert_eq!(rpc(&mut s, 99, "resources/read", json!({"uri": "lightcraft://nope"}))["error"]["code"], -32002);
}

/// `select_photos` with an id that is not in the library is a tool error, and the photo that was
/// active stays active (#182).
#[test]
fn select_photos_rejects_unknown_ids_and_keeps_the_active_photo() {
    let mut b = Headless::demo();
    let first = b.session.visible_cloned()[0];
    let r = call_tool(&mut b, "select_photos", &json!({"ids": [first.0]}));
    assert!(!r.is_error, "{r:?}");
    let r = call_tool(&mut b, "select_photos", &json!({"ids": [9999]}));
    assert!(r.is_error, "{r:?}");
    assert!(r.content[0]["text"].as_str().unwrap().contains("no such photo 9999"), "{r:?}");
    assert_eq!(b.session.active(), Some(first));
    let r = call_tool(&mut b, "get_develop", &json!({}));
    assert!(!r.is_error, "{r:?}");
    let r = call_tool(&mut b, "get_develop", &json!({"id": 9999}));
    assert!(r.is_error, "{r:?}");
    let r = call_tool(&mut b, "set_develop", &json!({"id": 9999, "values": {"light.exposure": 1.0}}));
    assert!(r.is_error, "{r:?}");
    assert_eq!(b.session.active(), Some(first));
}

#[test]
fn core_tools_have_hints_and_reject_unknown_keys() {
    for compact in [false, true] {
        let mut s = server().with_command_tools(!compact);
        let list = rpc(&mut s, 1, "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        for name in ["command_list", "command_run", "command_batch", "doc_inspect", "render_preview", "render_photo"] {
            assert!(tools.iter().any(|t| t["name"] == name), "missing {name}");
        }
        for name in ["list_commands", "run_command", "inspect_ui"] {
            assert!(!tools.iter().any(|t| t["name"] == name), "{name} is listed");
        }
        for t in tools {
            assert!(!t["title"].as_str().unwrap().is_empty());
            for hint in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
                assert!(t["annotations"][hint].is_boolean(), "{t}");
            }
        }
        for name in ["command_list", "command_run", "command_batch", "doc_inspect", "render_preview", "query_photos"] {
            let r = rpc(&mut s, 2, "tools/call", json!({"name":name,"arguments":{"misspelled":true}}));
            assert_eq!(r["error"]["code"], -32602, "{r}");
            assert!(r["error"]["message"].as_str().unwrap().contains("misspelled"), "{r}");
        }
        let preview = tools.iter().find(|t| t["name"] == "render_preview").unwrap();
        assert_eq!(preview["annotations"]["readOnlyHint"], true);
        assert!(preview["inputSchema"]["properties"].get("path").is_none());
        let writer = tools.iter().find(|t| t["name"] == "render_photo").unwrap();
        assert_eq!(writer["annotations"]["readOnlyHint"], false);
        let export = tools.iter().find(|t| t["name"] == "export").unwrap();
        for key in lightcraft_engine::export::OPTION_PARAMS.iter().chain(lightcraft_engine::export::TARGET_PARAMS) {
            assert!(export["inputSchema"]["properties"].get(*key).is_some(), "missing export argument {key}");
        }
        let before = rpc(&mut s, 2, "resources/read", json!({"uri":"lightcraft://library"}));
        let image = rpc(&mut s, 2, "tools/call", json!({"name":"render_preview","arguments":{"max_side":64}}));
        assert_eq!(image["result"]["isError"], false, "{image}");
        assert!(image["result"]["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));
        assert_eq!(before, rpc(&mut s, 2, "resources/read", json!({"uri":"lightcraft://library"})));
        let batch = json!({"steps":[{"id":"catalog.stats"},{"id":"no.such"},{"id":"catalog.stats"}],"stop_on_error":false});
        let r = rpc(&mut s, 3, "tools/call", json!({"name":"command_batch","arguments":batch}));
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["structuredContent"]["completed"], 2);
        assert_eq!(r["result"]["structuredContent"]["failed"], 1);
        let r = rpc(&mut s, 4, "tools/call", json!({"name":"command_batch","arguments":{"steps":[{"id":"no.such"},{"id":"catalog.stats"}]}}));
        assert_eq!(r["result"]["structuredContent"]["completed"], 0);
        assert_eq!(r["result"]["structuredContent"]["results"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn core_resources_match_tools_after_parse_error() {
    let mut s = server();
    let bad: Value = serde_json::from_str(&s.handle_line("{bad").unwrap()).unwrap();
    assert_eq!(bad["error"]["code"], -32700);
    assert!(bad["id"].is_null());
    let list = rpc(&mut s, 1, "resources/list", json!({}));
    for (uri, tool) in [("lightcraft://document", "doc_inspect"), ("lightcraft://commands", "command_list")] {
        assert!(list["result"]["resources"].as_array().unwrap().iter().any(|r| r["uri"] == uri));
        let resource = rpc(&mut s, 2, "resources/read", json!({"uri":uri}));
        let call = rpc(&mut s, 3, "tools/call", json!({"name":tool,"arguments":{}}));
        let a: Value = serde_json::from_str(resource["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        let b: Value = serde_json::from_str(call["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(a, b);
    }
    let old = rpc(&mut s, 4, "resources/read", json!({"uri":"lightcraft://library"}));
    assert!(old["result"]["contents"].is_array(), "{old}");
}

#[test]
fn escaped_tool_panic_is_an_error_and_session_survives() {
    struct Faulty {
        inner: Headless,
        fail: bool,
    }
    impl Backend for Faulty {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
            if method == "engine.execute" && params["command"] == "catalog.stats" && std::mem::take(&mut self.fail) {
                panic!("synthetic backend panic");
            }
            self.inner.call(method, params)
        }
        fn has_ui(&self) -> bool {
            false
        }
        fn describe(&self) -> String {
            "test".into()
        }
    }
    let mut s = Server::new(Box::new(Faulty { inner: Headless::demo(), fail: true }));
    let params = json!({"name":"command_run","arguments":{"id":"catalog.stats"}});
    let r = rpc(&mut s, 1, "tools/call", params.clone());
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r.to_string().contains("synthetic backend panic"));
    assert_eq!(rpc(&mut s, 2, "tools/call", params)["result"]["isError"], false);
    assert!(rpc(&mut s, 3, "ping", json!({}))["result"].is_object());
}

#[test]
fn modern_requests_receive_result_and_cache_fields() {
    let mut s = server();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28"});
    for (method, mut params) in [
        ("tools/list", json!({})),
        ("resources/list", json!({})),
        ("resources/templates/list", json!({})),
        ("resources/read", json!({"uri":"lightcraft://library"})),
    ] {
        params["_meta"] = meta.clone();
        let r = rpc(&mut s, 1, method, params);
        assert_eq!(r["result"]["resultType"], "complete", "{r}");
        assert_eq!(r["result"]["cacheScope"], "private");
        assert_eq!(r["result"]["ttlMs"], if method == "resources/read" { 0 } else { 600_000 });
    }
    assert!(rpc(&mut s, 2, "tools/list", json!({}))["result"].get("resultType").is_none());
}

#[test]
fn missing_metadata_queries_refuse_an_unfiltered_page_after_reconnecting() {
    struct Window {
        app: Headless,
        older: bool,
    }
    impl Backend for Window {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
            if self.older && method == "engine.execute" && params["command"] == "catalog.query" {
                // A window that ignores the unknown filter can still send a plausible page.
                return Ok(json!({"total": 1, "photos": [{"id": 42}]}));
            }
            self.app.call(method, params)
        }
        fn has_ui(&self) -> bool {
            true
        }
        fn describe(&self) -> String {
            "connected window".into()
        }
    }
    let mut window = Window { app: Headless::demo(), older: false };
    let args = json!({"filter":{"missing":"caption"}, "limit":1});
    let current = call_tool(&mut window, "query_photos", &args);
    assert!(!current.is_error, "{current:?}");
    window.older = true;
    let nested = json!({"filter":{"ruleSet":{"rules":[{"group":{"rules":[{"field":"missing","op":"is","value":"gps"}]}}]}}});
    for (name, query) in [("query_photos", &args), ("cmd_catalog_query", &nested)] {
        let r = call_tool(&mut window, name, query);
        assert!(r.is_error && r.structured.is_none(), "{r:?}");
    }
    let ordinary = call_tool(&mut window, "query_photos", &json!({"filter":{"rating":3}}));
    assert!(!ordinary.is_error, "{ordinary:?}");
}

/// A running app's control channel, as far as the MCP server can tell: it records each call.
struct Recorder(Vec<(String, Value)>);

impl Backend for Recorder {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.0.push((method.to_string(), params));
        if method == "engine.commands" {
            return Ok(json!([{"id":"library.import","params":"{paths, mode?, keywords?, organize?, rename?}"}]));
        }
        Ok(Value::Null)
    }
    fn has_ui(&self) -> bool {
        true
    }
    fn describe(&self) -> String {
        "recorder".into()
    }
}

/// With the app attached, agents cut, copy and paste in its text fields (`clipboard`).
#[test]
fn the_clipboard_tool_cuts_copies_and_pastes_in_the_app() {
    let names: Vec<String> = crate::tools::helper_tools(true).iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
    assert!(names.iter().any(|n| n == "clipboard"), "{names:?}");
    assert!(!crate::tools::helper_tools(false).iter().any(|t| t["name"] == "clipboard"), "not without the app");
    let mut b = Recorder(vec![]);
    let r = call_tool(&mut b, "clipboard", &json!({"action": "paste", "text": "travel"}));
    assert!(!r.is_error, "{r:?}");
    assert_eq!(b.0, vec![("ui.clipboard".to_string(), json!({"action": "paste", "text": "travel"}))]);
}

/// A running app that writes the PNG `ui.render` / `ui.screenshot` ask for. It notes each path and
/// what its folder looked like then; with `dies_mid_write` it leaves a half-written temp file and
/// fails instead, like an app that quits part-way through.
struct PngWriter {
    seen: Vec<(std::path::PathBuf, Option<std::fs::Metadata>)>,
    dies_mid_write: bool,
}

impl Backend for PngWriter {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        assert!(matches!(method, "ui.render" | "ui.screenshot"), "{method}");
        let path = std::path::PathBuf::from(params["path"].as_str().unwrap());
        self.seen.push((path.clone(), path.parent().and_then(|d| std::fs::symlink_metadata(d).ok())));
        if self.dies_mid_write {
            std::fs::write(path.with_file_name(".lightcraft-mcp-test.tmp"), b"half a png").unwrap();
            return Err("connection closed".into());
        }
        crate::write_image(&path, &lightcraft_raster::Rgba8::new(1, 1), 92)?;
        Ok(json!({"width": 1, "height": 1}))
    }
    fn has_ui(&self) -> bool {
        true
    }
    fn describe(&self) -> String {
        "png writer".into()
    }
}

/// Renders and screenshots reach the agent through a PNG the app writes. In a shared /tmp other
/// users could read it or take its predictable name first and make the render fail, so it goes in
/// a new folder of its own, private on Unix, that is gone afterwards even when the write fails
/// (#2573).
#[test]
fn render_and_screenshot_pngs_go_through_a_private_folder() {
    let mut b = PngWriter { seen: vec![], dies_mid_write: false };
    for (tool, args) in [("render_photo", json!({"id": 1})), ("render_preview", json!({"id": 1})), ("screenshot", json!({}))] {
        let r = call_tool(&mut b, tool, &args);
        assert!(!r.is_error, "{tool}: {r:?}");
        assert_eq!(r.image().map(|(_, mime)| mime), Some("image/png"), "{tool}: {r:?}");
    }
    b.dies_mid_write = true;
    assert!(call_tool(&mut b, "screenshot", &json!({})).is_error);
    assert_eq!(b.seen.len(), 4);
    let temp = std::env::temp_dir();
    let mut folders = vec![];
    for (file, folder) in &b.seen {
        let dir = file.parent().unwrap();
        let meta = folder.as_ref().unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink(), "{}", dir.display());
        assert_ne!(dir, temp, "{} is right in the shared temp dir", file.display());
        assert_eq!(dir.parent(), Some(temp.as_path()), "{}", file.display());
        assert!(dir.file_name().unwrap().to_string_lossy().starts_with("lightcraft-mcp-"), "{}", dir.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(meta.permissions().mode() & 0o777, 0o700, "{}", dir.display());
        }
        assert!(!dir.exists(), "{} was left behind", dir.display());
        assert!(!folders.contains(&dir), "{} was used twice", dir.display());
        folders.push(dir);
    }
}

/// A relative save `path` is made absolute in this process before the desktop checks it, so the check
/// and the write name the same file whatever the two processes' working directories are (#4157, #5189).
#[test]
fn a_relative_save_path_is_checked_and_written_as_the_same_absolute_path() {
    struct Rec(Vec<(String, Value)>);
    impl Backend for Rec {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
            self.0.push((method.into(), params.clone()));
            match method {
                "engine.execute" => Ok(json!({})),
                "ui.render" | "ui.screenshot" => {
                    let path = std::path::PathBuf::from(params["path"].as_str().ok_or("no path")?);
                    crate::write_image(&path, &lightcraft_raster::Rgba8::new(1, 1), 92)?;
                    Ok(json!({"width": 1, "height": 1}))
                }
                _ => Err(format!("unexpected {method}")),
            }
        }
        fn has_ui(&self) -> bool {
            true
        }
        fn describe(&self) -> String {
            "rec".into()
        }
    }
    /// Removes the folder the test made in the working directory, even when an assertion fails.
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    for (tool, id) in [("render_photo", Some(1)), ("screenshot", None)] {
        let dir = format!("lightcraft-mcp-save-test-{}-{tool}", std::process::id());
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone().into());
        let rel = format!("{dir}/x.png");
        let mut args = json!({"path": rel});
        if let Some(id) = id {
            args["id"] = json!(id);
        }
        let mut b = Rec(Vec::new());
        let r = call_tool(&mut b, tool, &args);
        assert!(!r.is_error, "{tool}: {r:?}");
        let checked =
            b.0.iter()
                .find(|(m, p)| m == "engine.execute" && p["command"] == "export.checkTarget")
                .unwrap_or_else(|| panic!("{tool}: the target was checked"));
        let checked = checked.1["params"]["path"].as_str().unwrap();
        assert!(std::path::Path::new(checked).is_absolute(), "{tool}: {checked}");
        assert_eq!(r.structured.as_ref().and_then(|s| s["path"].as_str()), Some(checked), "{tool}: {r:?}");
        assert!(std::path::Path::new(checked).is_file(), "{tool}: nothing written at {checked}");
        assert_eq!(
            std::path::Path::new(checked),
            std::path::absolute(&rel).unwrap(),
            "{tool}: not resolved against this process's working directory"
        );
    }
}

/// Issue #4496: the Gemini API takes only string `enum`s in a tool's parameters and refuses the whole tool list
/// (400) for one integer enum, so no helper tool declares one.
#[test]
fn every_enum_in_the_helper_tools_is_a_list_of_strings() {
    fn check(at: &str, v: &Value, bad: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(e) = m.get("enum")
                    && !e.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))
                {
                    bad.push(format!("{at}: {e}"));
                }
                for (k, x) in m {
                    check(&format!("{at}.{k}"), x, bad);
                }
            }
            Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| check(&format!("{at}[{i}]"), x, bad)),
            _ => {}
        }
    }
    let mut bad = Vec::new();
    for has_ui in [false, true] {
        for t in crate::tools::helper_tools(has_ui) {
            check(t["name"].as_str().unwrap_or("?"), &t["inputSchema"], &mut bad);
        }
    }
    assert!(bad.is_empty(), "non-string enums: {bad:?}");
}

/// A wrong type or a missing required argument is an error naming the argument, not a silent default.
#[test]
fn helper_arguments_are_checked_for_type_and_required_keys() {
    use crate::tools::check_args;
    let rejected = [
        ("render_photo", json!({"size": "800"}), "size"),
        ("set_develop", json!({"values": {"light.exposure": "0.5"}}), "light.exposure"),
        ("select_photos", json!({"ids": 3}), "ids"),
        ("select_photos", json!({"ids": ["a"]}), "ids[0]"),
        ("render_photo", json!({"size": 800.5}), "size"),
        ("render_photo", json!({"size": 800.0}), "size"),
        ("import", json!({"paths": "/a.jpg"}), "paths"),
        ("apply_preset", json!({}), "preset"),
        ("apply_preset", Value::Null, "preset"),
        ("crop", json!({"rect": [0, 0, 1]}), "rect"),
        ("command_batch", json!({"steps": [{"params": {}}]}), "steps[0].id"),
        ("command_run", json!({"id": null}), "id"),
    ];
    for (tool, args, arg) in rejected {
        let e = check_args(tool, &args).expect_err(&format!("{tool} {args} should be rejected"));
        assert!(e.contains(arg) && e.contains(tool), "{tool} {args}: {e}");
    }
    let accepted = [
        ("render_photo", json!({"size": 800})),
        ("set_develop", json!({"values": {"light.exposure": 0.5}})),
        ("select_photos", json!({"ids": [1, 2]})),
        ("apply_preset", json!({"preset": "p", "amount": 50})),
        ("command_list", Value::Null),
        // handlers read a null optional argument as "not given"
        ("command_run", json!({"id": "catalog.stats", "params": null})),
        ("render_preview", json!({"id": null, "max_side": 512})),
        ("command_batch", json!({"steps": [{"id": "catalog.stats", "params": null}]})),
        // generated command tools are not checked here
        ("cmd_photo_rate", json!({"rating": "four"})),
    ];
    for (tool, args) in accepted {
        assert_eq!(check_args(tool, &args), Ok(()), "{tool} {args}");
    }
    // a non-object stays an error, and so does a misspelled key
    assert!(check_args("render_photo", &json!(3)).is_err());
    assert!(check_args("render_photo", &json!({"sizee": 1})).unwrap_err().contains("sizee"));
}

/// A schema whose `required` names a key it does not declare could never be satisfied.
#[test]
fn every_required_helper_argument_is_declared() {
    for t in crate::tools::helper_tools(true) {
        let schema = &t["inputSchema"];
        for k in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            assert!(schema["properties"].get(k).is_some(), "{}: required `{k}` is not a property", t["name"]);
        }
    }
}

/// Both templates are listed, and a photo that is not the active one reads by id without the
/// selection moving; unknown and malformed ids are not found.
#[test]
fn resource_templates_read_any_photo_without_changing_the_selection() {
    let mut hl = Headless::demo();
    let ids: Vec<u64> = hl.session.visible_cloned().iter().map(|p| p.0).collect();
    let mut s = Server::new(Box::new(hl));
    let r = rpc(&mut s, 1, "resources/templates/list", json!({}));
    let templates = r["result"]["resourceTemplates"].as_array().unwrap();
    for prefix in ["lightcraft://photo/", "lightcraft://develop/"] {
        let t = templates.iter().find(|t| t["uriTemplate"].as_str().is_some_and(|u| u.starts_with(prefix) && u.contains("{id}"))).unwrap();
        for key in ["name", "title", "description"] {
            assert!(!t[key].as_str().unwrap().is_empty(), "{t}");
        }
        assert_eq!(t["mimeType"], "application/json");
    }
    let select = rpc(&mut s, 2, "tools/call", json!({"name": "select_photos", "arguments": {"ids": [ids[0]]}}));
    assert_eq!(select["result"]["isError"], false, "{select}");
    let before = rpc(&mut s, 3, "resources/read", json!({"uri": "lightcraft://library"}));
    let other = ids[1];
    let read = |s: &mut Server, uri: &str| rpc(s, 4, "resources/read", json!({"uri": uri}));
    let photo_uri = format!("lightcraft://photo/{other}");
    let r = read(&mut s, &photo_uri);
    assert_eq!(r["result"]["contents"][0]["uri"], photo_uri.as_str(), "{r}");
    let photo: Value = serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(photo["id"], other);
    assert_ne!(photo["id"], ids[0]);
    let develop_uri = format!("lightcraft://develop/{other}");
    let r = read(&mut s, &develop_uri);
    assert_eq!(r["result"]["contents"][0]["uri"], develop_uri.as_str(), "{r}");
    let develop: Value = serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(develop.is_object());
    assert_eq!(before["result"], read(&mut s, "lightcraft://library")["result"], "reading by id leaves the selection alone");
    // the literal URIs still read the active photo
    let active: Value = serde_json::from_str(read(&mut s, "lightcraft://photo/active")["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(active["id"], ids[0]);
    for uri in [
        "lightcraft://photo/999999999",
        "lightcraft://develop/999999999",
        "lightcraft://photo/abc",
        "lightcraft://photo/",
        "lightcraft://photo/+1",
        "lightcraft://photo/1/2",
        "lightcraft://develop/-1",
    ] {
        assert_eq!(read(&mut s, uri)["error"]["code"], -32002, "{uri}");
    }
}

/// Check the subset used by our output schemas: type (including unions), properties, required,
/// and items. Extra keys are allowed, and a node without a type can hold any JSON value.
fn conforms(schema: &Value, value: &Value) -> Result<(), String> {
    fn matches_type(ty: &str, value: &Value) -> bool {
        match ty {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "null" => value.is_null(),
            other => panic!("unchecked output schema type {other}"),
        }
    }

    fn check(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
        if let Some(ty) = schema.get("type") {
            let matches = match ty {
                Value::String(ty) => matches_type(ty, value),
                Value::Array(types) => types.iter().any(|ty| matches_type(ty.as_str().expect("type union member is a string"), value)),
                _ => panic!("invalid output schema type at {path}: {ty}"),
            };
            if !matches {
                return Err(format!("{path}: expected {ty}, got {value}"));
            }
        }
        if let Some(obj) = value.as_object() {
            if let Some(required) = schema["required"].as_array() {
                for key in required {
                    let key = key.as_str().expect("required key is a string");
                    if !obj.contains_key(key) {
                        return Err(format!("{path}.{key}: missing required key"));
                    }
                }
            }
            if let Some(properties) = schema["properties"].as_object() {
                for (key, prop) in properties {
                    if let Some(value) = obj.get(key) {
                        check(prop, value, &format!("{path}.{key}"))?;
                    }
                }
            }
        }
        if let (Some(items), Some(values)) = (schema.get("items"), value.as_array()) {
            for (i, value) in values.iter().enumerate() {
                check(items, value, &format!("{path}[{i}]"))?;
            }
        }
        Ok(())
    }

    if !value.is_object() {
        return Err("structuredContent is not an object".into());
    }
    check(schema, value, "structuredContent")
}

/// The `set_develop` output contract checks each control, not just the array that contains them.
#[test]
fn set_develop_output_schema_checks_each_control() {
    let mut s = server();
    let list = rpc(&mut s, 1, "tools/list", json!({}));
    let tool = list["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "set_develop").unwrap();
    let schema = tool.get("outputSchema").expect("set_develop advertises an output schema");
    let valid = json!({"ok": true, "controls": [{"id": "light.exposure", "value": 0.5}, {"id": "light.exposure", "value": null, "extra": true}]});
    assert_eq!(conforms(schema, &valid), Ok(()));
    for (control, field) in [
        (json!({"id": 7, "value": 0.5}), "id"),
        (json!({"id": "light.exposure", "value": "bad"}), "value"),
        (json!({"id": "light.exposure"}), "value"),
    ] {
        let invalid = json!({"ok": true, "controls": [valid["controls"][0].clone(), control]});
        let error = conforms(schema, &invalid).expect_err("an invalid nested control passes the output contract check");
        assert!(error.starts_with(&format!("structuredContent.controls[1].{field}:")), "{error}");
    }
}

/// A tool that declares `outputSchema` returns `structuredContent` that conforms to it.
#[test]
fn tools_with_an_output_schema_return_conforming_structured_content() {
    let base = std::env::temp_dir().join(format!("lc-mcp-output-schema-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[20, 3, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(base.join("a.png"), png).unwrap();
    let mut s = server();
    let list = rpc(&mut s, 1, "tools/list", json!({}));
    let mut checked = Vec::new();
    for t in list["result"]["tools"].as_array().unwrap() {
        let name = t["name"].as_str().unwrap();
        let Some(schema) = t.get("outputSchema") else { continue };
        assert_eq!(schema["type"], "object", "{name}");
        // (the screenshot tools need the desktop app, so they are not listed here)
        let args = match name {
            "render_preview" => json!({"max_side": 64}),
            "render_photo" => json!({"size": 64}),
            "set_develop" => json!({"values": {"light.exposure": 0.5}}),
            "command_batch" => json!({"steps": [{"id": "catalog.stats"}]}),
            "import" => json!({"paths": [base.join("a.png").to_string_lossy()]}),
            other => panic!("{other} declares outputSchema: add a sample call"),
        };
        let r = rpc(&mut s, 2, "tools/call", json!({"name": name, "arguments": args}));
        assert_eq!(r["result"]["isError"], false, "{name}: {r}");
        conforms(schema, &r["result"]["structuredContent"]).unwrap_or_else(|e| panic!("{name}: {e}: {r}"));
        checked.push(name.to_string());
    }
    assert!(checked.len() >= 4, "{checked:?}");
    // a batch with failing steps is an error result that still conforms
    let schema = list["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "command_batch").unwrap()["outputSchema"].clone();
    let r = rpc(&mut s, 3, "tools/call", json!({"name": "command_batch", "arguments": {"steps": [{"id": "no.such"}]}}));
    assert_eq!(r["result"]["isError"], true);
    conforms(&schema, &r["result"]["structuredContent"]).unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

/// Image tools carry their metadata as `structuredContent` next to the image.
#[test]
fn render_preview_returns_structured_size() {
    let mut s = server();
    let r = rpc(&mut s, 1, "tools/call", json!({"name": "render_preview", "arguments": {"max_side": 64}}));
    let sc = &r["result"]["structuredContent"];
    let (w, h) = (sc["width"].as_u64().unwrap(), sc["height"].as_u64().unwrap());
    assert!(w > 0 && h > 0 && w.max(h) <= 64, "{sc}");
    assert!(r["result"]["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));
}

#[test]
fn removing_originals_requires_a_server_grant_across_command_routes() {
    let mut s = server();
    let trash = json!({"id":"library.emptyRecentlyDeleted", "params":{"files":"trash"}});
    for (name, args) in [
        ("command_run", json!({"id":"photo.trashFiles"})),
        ("run_command", json!({"command":"dialog.trashFiles"})),
        ("cmd_photo_trashFiles", json!({})),
        ("command_batch", json!({"steps":[trash]})),
    ] {
        let result = rpc(&mut s, 1, "tools/call", json!({"name":name,"arguments":args}));
        assert!(result["result"]["isError"] == true && result.to_string().contains("--allow-trash-files"), "{result}");
    }
    let run = |s: &mut Server, args: Value| rpc(s, 2, "tools/call", json!({"name":"command_run","arguments":args}));
    assert_eq!(run(&mut s, json!({"id":"library.emptyRecentlyDeleted"}))["result"]["isError"], false);
    assert_eq!(run(&mut s.with_trash_files(true), trash)["result"]["isError"], false);
}

#[test]
fn trash_redo_requires_a_server_grant_across_command_routes() {
    use lightcraft_engine::trash::{Bin, BinError};
    use std::path::{Path, PathBuf};

    // Demo photos have no files. A stand-in Trash lets them exercise history on every platform.
    struct DemoBin;
    impl Bin for DemoBin {
        fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
            panic!("demo photos have no files to trash: {}", path.display());
        }
    }

    let mut session = lightcraft_engine::Session::with_demo();
    session.trash = std::sync::Arc::new(DemoBin);
    let id = session.active().unwrap().0;
    session.execute("photo.rate", &json!({"rating": 1})).unwrap();
    assert_eq!(session.execute("photo.trashFiles", &json!({"ids": [id]})).unwrap()["removed"], 1);
    session.execute("edit.undo", &json!({})).unwrap();
    session.execute("edit.undo", &json!({})).unwrap();
    let mut s = Server::new(Box::new(Headless::new(session)));
    let call = |s: &mut Server, name: &str, args: Value| rpc(s, 1, "tools/call", json!({"name": name, "arguments": args}))["result"].clone();
    let spoof = json!({(lightcraft_engine::REDO_WITHOUT_TRASH): false});
    let redo = json!({"id": "edit.redo", "params": spoof});

    // Two steps in one request see different redo entries. Only the rating is applied.
    let batch = call(&mut s, "command_batch", json!({"steps": [redo, redo]}));
    assert_eq!(batch["structuredContent"]["completed"], 1, "{batch}");
    assert_eq!(batch["structuredContent"]["failed"], 1, "{batch}");
    assert!(batch["structuredContent"]["results"][1]["error"].as_str().unwrap().contains("--allow-trash-files"), "{batch}");

    for (name, args) in [("command_run", redo), ("run_command", json!({"command": "edit.redo", "params": spoof})), ("cmd_edit_redo", spoof)] {
        let result = call(&mut s, name, args);
        assert!(result["isError"] == true && result.to_string().contains("--allow-trash-files"), "{result}");
    }
    let result = call(&mut s.with_trash_files(true), "cmd_edit_redo", json!({(lightcraft_engine::REDO_WITHOUT_TRASH): true}));
    assert_eq!(result["isError"], false, "{result}");
}

/// Edit In answers with its copies and `notSaved` when the library can't be saved (#6116): a batch keeps the copies
/// in the step's result, counts the step as failed and stops there, as for any other command's failed save.
#[test]
fn a_batch_stops_at_copies_that_could_not_be_saved() {
    struct Unsaved;
    impl Backend for Unsaved {
        fn call(&mut self, _: &str, _: Value) -> Result<Value, String> {
            Ok(json!({"copies": [{"id": 1}], "notSaved": "disk full"}))
        }
        fn has_ui(&self) -> bool {
            false
        }
        fn describe(&self) -> String {
            "unsaved".into()
        }
    }
    // (each command alone is an error too, and keeps the copies)
    for (tool, args) in [("command_run", json!({"id": "photo.editExternal"})), ("cmd_photo_editExternal", json!({}))] {
        let r = call_tool(&mut Unsaved, tool, &args);
        assert!(r.is_error && r.structured.is_some_and(|v| v["copies"][0]["id"] == 1), "{tool}");
    }
    let steps = json!([{"id": "photo.editExternal"}, {"id": "photo.editExternal"}]);
    let r = call_tool(&mut Unsaved, "command_batch", &json!({"steps": steps}));
    assert!(r.is_error);
    let v = r.structured.expect("counts");
    assert_eq!(v["failed"], 1, "{v}");
    assert_eq!(v["results"].as_array().map(Vec::len), Some(1), "stopped: {v}");
    assert_eq!(v["results"][0]["result"]["copies"][0]["id"], 1, "{v}");
}

/// An import that added its rows but could not write them to disk (#7125) counts as failed for a runner of several
/// commands; the same rows saved do not.
#[test]
fn an_import_that_could_not_be_saved_counts_as_failed() {
    assert!(crate::result_failed(&json!({"imported": [{"name": "Glow"}], "failed": [], "notSaved": "disk full"})));
    assert!(!crate::result_failed(&json!({"imported": [{"name": "Glow"}], "failed": []})));
    // so does an export that wrote its files or sheet but could not save their History boundaries
    assert!(crate::result_failed(&json!({"files": [{"path": "a.jpg"}], "notSaved": "disk full"})));
    assert!(crate::result_failed(&json!({"path": "sheet.pdf", "pages": 1, "notSaved": "disk full"})));
}

/// Edit In and Open Original answer with what they did when the editor doesn't open a file, or a photo gets no copy: a
/// runner of several commands counts that as failed (#7405). A list of failed files, as an import has it, doesn't.
#[test]
fn an_editor_that_did_not_open_counts_as_failed() {
    let copies = json!([{"id": 1, "path": "a.tif"}]);
    for failed in [
        json!({"copies": copies, "failed": "no such app"}),
        json!({"opened": [{"id": 1}], "skipped": [], "failed": "no such app"}),
        json!({"copies": copies, "notMade": [{"id": 2, "error": "can't be read"}], "failed": null}),
    ] {
        assert!(crate::result_failed(&failed), "{failed}");
    }
    for fine in [
        json!({"copies": copies, "failed": null}),
        json!({"copies": copies, "notMade": [], "failed": null}),
        json!({"opened": [{"id": 1}], "skipped": [{"id": 2}], "failed": null}),
        json!({"imported": [1], "failed": [["b.png", "invalid"]]}),
    ] {
        assert!(!crate::result_failed(&fine), "{fine}");
    }
}

/// The report of files erased for good comes back with `notSaved` when the library can't be saved (#6624): a batch
/// keeps it, counts the step as failed and stops there.
#[test]
fn a_batch_stops_at_erased_files_that_could_not_be_saved() {
    struct Unsaved;
    impl Backend for Unsaved {
        fn call(&mut self, _: &str, _: Value) -> Result<Value, String> {
            Ok(json!({"removed": 1, "erased": 1, "notSaved": "disk full"}))
        }
        fn has_ui(&self) -> bool {
            false
        }
        fn describe(&self) -> String {
            "unsaved".into()
        }
    }
    let steps = json!([{"id": "photo.trashFiles"}, {"id": "photo.trashFiles"}]);
    let r = crate::tools::call_tool_with_access(&mut Unsaved, "command_batch", &json!({"steps": steps}), true);
    assert!(r.is_error);
    let v = r.structured.expect("counts");
    assert_eq!(v["failed"], 1, "{v}");
    assert_eq!(v["results"].as_array().map(Vec::len), Some(1), "stopped: {v}");
    assert_eq!(v["results"][0]["result"]["erased"], 1, "{v}");
}

/// A lost-file report keeps its recovery warning and counts as failed when the catalog save fails.
#[test]
fn lost_file_reports_are_kept_when_the_catalog_could_not_be_saved() {
    struct Unsaved(Value);
    impl Backend for Unsaved {
        fn call(&mut self, _: &str, _: Value) -> Result<Value, String> {
            Ok(self.0.clone())
        }
        fn has_ui(&self) -> bool {
            false
        }
        fn describe(&self) -> String {
            "unsaved".into()
        }
    }
    for (command, report) in [
        (
            "library.emptyRecentlyDeleted",
            json!({"removed": 1, "erased": 0, "sidecarsLost": [], "failed": [{"id": 7, "why": "Look for it in the Recycle Bin"}], "notSaved": "disk full"}),
        ),
        (
            "photo.trashFiles",
            json!({"removed": 1, "erased": 0, "sidecarsLost": [{"path": "a.xmp", "why": "Look for it in the Recycle Bin"}], "notSaved": "disk full"}),
        ),
        ("edit.redo", json!({"redone": "Look for it in the Recycle Bin", "notSaved": "disk full"})),
        ("edit.undo", json!({"undone": "Look for it in the Recycle Bin", "notSaved": "disk full"})),
    ] {
        let steps = json!([{"id": command}, {"id": command}]);
        let mut backend = Unsaved(report.clone());
        let r = crate::tools::call_tool_with_access(&mut backend, "command_batch", &json!({"steps": steps}), true);
        assert!(r.is_error);
        let v = r.structured.expect("counts");
        assert_eq!(v["failed"], 1, "{v}");
        assert_eq!(v["results"].as_array().map(Vec::len), Some(1), "stopped: {v}");
        assert_eq!(v["results"][0]["result"], report, "{v}");
        let r = crate::tools::call_tool_with_access(&mut backend, "command_run", &json!({"id": command}), true);
        assert!(r.is_error);
        assert_eq!(r.structured, Some(report));
    }
}
