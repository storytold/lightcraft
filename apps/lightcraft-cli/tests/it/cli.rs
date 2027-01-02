//! End-to-end tests of the `lightcraft-cli` binary: `mcp` over real stdio pipes, `render`, `commands`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::binary;

#[test]
fn contact_sheet_exports_pdf_and_protects_originals() {
    let input = tmp("contact-sheet-input.png");
    gradient_png(&input);
    let out = tmp("contact-sheet.pdf");
    let (ok, lines, err) = run_cli(
        &[
            "--import",
            input.to_str().unwrap(),
            "export.contactSheet",
            &format!("path={}", out.display()),
            "paper=letter",
            "landscape=true",
            "columns=2",
            "rows=3",
        ],
        None,
    );
    assert!(ok, "{err}: {lines:?}");
    assert_eq!(lines[0]["result"]["pages"], 1);
    assert_eq!(lines[0]["result"]["photos"], 1);
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.starts_with(b"%PDF-1.4"));
    assert!(String::from_utf8_lossy(&bytes).contains("/MediaBox [0 0 792.00 612.00]"));
    let before = std::fs::read(&input).unwrap();
    for target in [input.clone(), input.with_extension("xmp")] {
        if target != input {
            std::fs::write(&target, b"existing sidecar").unwrap();
        }
        let (ok, _, _) = run_cli(&["--import", input.to_str().unwrap(), "export.contactSheet", &format!("path={}", target.display())], None);
        assert!(!ok, "overwrote protected file");
    }
    assert_eq!(std::fs::read(&input).unwrap(), before);
    assert_eq!(std::fs::read(input.with_extension("xmp")).unwrap(), b"existing sidecar");
    let prior = std::fs::read(&out).unwrap();
    let (ok, _, _) = run_cli(&["--import", input.to_str().unwrap(), "export.contactSheet", &format!("path={}", out.display()), "columns=0"], None);
    assert!(!ok);
    assert_eq!(std::fs::read(&out).unwrap(), prior, "failed export changed prior output");
}

#[test]
fn print_commands_chain_into_a_picture_package_pdf() {
    let input = tmp("print-input.png");
    gradient_png(&input);
    let out = tmp("print.pdf");
    let (ok, lines, err) = run_cli(
        &[
            "--import",
            input.to_str().unwrap(),
            "print.set",
            r#"layout={"style":"picturePackage","page":{"paper":"4x6","orientation":"landscape"}}"#,
            r#"image={"zoomToFill":true,"borderEnabled":true,"borderWidth":0.05}"#,
            "job={\"ppi\":72}",
            "print.cell.add",
            "width=1.5",
            "height=1",
            "print.cell.add",
            "width=1.5",
            "height=1",
            "print.layout.autoLayout",
            "print.exportPdf",
            &format!("path={}", out.display()),
        ],
        None,
    );
    assert!(ok, "{err}: {lines:?}");
    let export = lines.last().unwrap();
    assert_eq!((export["result"]["pages"].as_u64(), export["result"]["photos"].as_u64()), (Some(1), Some(1)));
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&bytes);
    let at = text.find("/MediaBox [").unwrap() + "/MediaBox [".len();
    let nums: Vec<f64> = text[at..].split(']').next().unwrap().split_whitespace().map(|v| v.parse().unwrap()).collect();
    assert_eq!((nums[2], nums[3]), (432.0, 288.0), "6 x 4 in");
    // a bad setting fails the run and writes nothing new
    let before = std::fs::read(&out).unwrap();
    let (ok, _, _) =
        run_cli(&["--import", input.to_str().unwrap(), "print.set", "job={\"ppi\":5}", "print.exportPdf", &format!("path={}", out.display())], None);
    assert!(!ok);
    assert_eq!(std::fs::read(&out).unwrap(), before);
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lightcraft-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn gradient_png(path: &std::path::Path) {
    let img = lightcraft_raster::Rgba8::from_fn(120, 80, |x, y| [(x * 2) as u8, (y * 3) as u8, 100, 255]);
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(path, png).unwrap();
}

/// PERF-CULL-5: `bench-cull` times a folder end to end and writes nothing next to the photos.
#[test]
fn bench_cull_times_a_folder_and_leaves_it_untouched() {
    let dir = tmp("bench-cull-src");
    std::fs::create_dir_all(&dir).unwrap();
    for (seed, name) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        // three different pictures (the same bytes would import as one photo)
        let img = lightcraft_raster::Rgba8::from_fn(120, 80, |x, y| [(x * 2) as u8, (y * 3) as u8, (seed * 80) as u8, 255]);
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    }
    // every file's name and bytes: nothing added, and no photo written into (CodeRabbit on #3577)
    let listing = |d: &std::path::Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
            .collect();
        v.sort();
        v
    };
    let before = listing(&dir);
    let work = tmp("bench-cull-work");
    let json_out = tmp("bench-cull.json");
    let r = Command::new(binary())
        .arg("bench-cull")
        .arg(&dir)
        .args(["--n", "3", "--copy", "1", "--work"])
        .arg(&work)
        .arg("--json")
        .arg(&json_out)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success(), "{stdout}{}", String::from_utf8_lossy(&r.stderr));
    assert!(stdout.contains("browse 3 photos") && stdout.contains("ms wall"), "{stdout}");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(v["browse"]["photos"], 3);
    assert_eq!(v["importAdd"]["photos"], 3);
    assert_eq!(v["importCopy"]["photos"], 1);
    assert_eq!(v["rate"]["n"], 3);
    // a folder smaller than the samples is measured on the photos it has, not reported empty
    for stage in ["camera1280", "camera2560", "cameraFull", "loupeRender"] {
        assert_eq!(v[stage]["n"], 3, "{stage}: {}", v[stage]);
    }
    assert_eq!(listing(&dir), before, "nothing written next to the photos");
    // results asked for in the source folder: refused, the photo untouched
    let photo = std::fs::read(dir.join("a.png")).unwrap();
    let r = Command::new(binary())
        .arg("bench-cull")
        .arg(&dir)
        .args(["--n", "0", "--work"])
        .arg(&work)
        .arg("--json")
        .arg(dir.join("a.png"))
        .output()
        .unwrap();
    assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("--json"), "{}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), photo);
    assert_eq!(listing(&dir), before);
    // a sample of the folder, no import
    let r = Command::new(binary()).arg("bench-cull").arg(&dir).args(["--files", "2", "--n", "0", "--work"]).arg(&work).output().unwrap();
    let stdout = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success() && stdout.contains("browse 2 photos (first files)") && !stdout.contains("import"), "{stdout}");
    // a bad folder is an error, not a panic
    let r = Command::new(binary()).args(["bench-cull", "/no/such/folder"]).output().unwrap();
    assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("not a folder"));
}

#[test]
fn calibrate_reads_raf_inputs_and_reports_bad_files() {
    let input = tmp("invalid.RAF");
    std::fs::write(&input, b"FUJIFILMCCD-RAW").unwrap();
    let out = tmp("raf-profiles");
    let result = Command::new(binary()).args(["calibrate", "--out"]).arg(&out).arg(&input).output().unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("1 of 1 raw files"), "RAF was silently ignored: {stderr}");
    assert!(stderr.contains("invalid.RAF") && stderr.contains("no profile written"), "{stderr}");
    assert!(!out.join("X-T4.json").exists(), "bad input must not produce a profile");
}

/// Every raw whose colour is fitted to its own JPEG is read, whatever its maker; a `.raw` only when it is Panasonic's.
#[test]
fn calibrate_finds_the_raws_of_every_maker_it_can_fit() {
    let shoot = tmp("calibrate-makers");
    std::fs::create_dir_all(&shoot).unwrap();
    for (name, bytes) in [("a.RW2", "IIU\0"), ("b.orf", "IIRO"), ("c.RAW", "IIU\0"), ("d.raw", "from another maker"), ("e.jpg", "")] {
        std::fs::write(shoot.join(name), bytes).unwrap();
    }
    let result = Command::new(binary()).args(["calibrate", "--out"]).arg(tmp("maker-profiles")).arg(&shoot).output().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(["a.RW2", "b.orf", "c.RAW"].iter().all(|read| stderr.contains(read)), "{stderr}");
    assert!(!stderr.contains("d.raw") && !stderr.contains("e.jpg"), "{stderr}");
}

fn mean(path: &std::path::Path) -> f64 {
    let d = lightcraft_codecs::decode(&std::fs::read(path).unwrap(), Default::default()).unwrap();
    let img = d.to_srgb8();
    img.data.iter().map(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) as f64).sum::<f64>() / (3 * img.data.len()) as f64
}

#[test]
fn mcp_over_stdio_sets_exposure_and_renders() {
    let input = tmp("in.png");
    gradient_png(&input);
    let mut child = Command::new(binary())
        .args(["mcp", input.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: u64, method: &str, params: Value| -> Value {
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], id);
        v
    };
    let init = rpc(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "cli-test", "version": "0"}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let tools = rpc(2, "tools/list", json!({}));
    // By default only the helper tools are listed; commands run through `command_run`.
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(!names.iter().any(|n| n.starts_with("cmd_")), "{names:?}");
    assert!(names.contains(&"command_run") && names.contains(&"command_list"), "{names:?}");
    let base = tmp("base.png");
    let bright = tmp("bright.png");
    let r = rpc(3, "tools/call", json!({"name": "render_photo", "arguments": {"path": base.to_str().unwrap()}}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let r = rpc(4, "tools/call", json!({"name": "set_develop", "arguments": {"values": {"light.exposure": 1.0}}}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let r = rpc(5, "tools/call", json!({"name": "render_photo", "arguments": {"path": bright.to_str().unwrap()}}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(r["result"]["content"][0]["type"], "image");
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let (a, b) = (mean(&base), mean(&bright));
    println!("cli mcp: mean sRGB exposure 0 → {a:.1}, +1 → {b:.1}");
    assert!(b > a + 10.0, "{a} → {b}");
}

/// Plain `mcp` with the suite's `AI-MCP` flag looks for the open window per call; with none open
/// it still lists its tools (without starting the app) and offers `agent_folders`, which names the
/// default agent folder and says the folders are not enforced. `--when-closed` belongs to that mode
/// only, and `--connect` works without a deprecation notice.
#[test]
fn mcp_window_options() {
    let config = tmp("mcp-window-config");
    let _ = std::fs::create_dir_all(&config);
    let mcp = |args: &[&str], flags: &str| {
        Command::new(binary())
            .arg("mcp")
            .args(args)
            .env("CRAFT_FLAGS", flags)
            .env("LIGHTCRAFT_CONFIG_DIR", &config)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let r = mcp(&["--when-closed", "later"], "AI-MCP");
    assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("launch, headless or error"), "{r:?}");
    for (args, flags) in [(&["--headless", "--when-closed", "launch"][..], "AI-MCP"), (&["--when-closed", "launch"][..], "-AI-MCP")] {
        let r = mcp(args, flags);
        assert!(!r.status.success() && String::from_utf8_lossy(&r.stderr).contains("--when-closed"), "{args:?} {flags}: {r:?}");
    }
    let r = mcp(&["--connect", "127.0.0.1:9"], "-AI-MCP");
    assert!(!String::from_utf8_lossy(&r.stderr).contains("deprecated"), "{r:?}");
    // no settings folder: no window to look for, so it works without one, as before
    let r = Command::new(binary()).arg("mcp").env("CRAFT_FLAGS", "AI-MCP").env("LIGHTCRAFT_CONFIG_DIR", "").stdin(Stdio::null()).output().unwrap();
    assert!(r.status.success() && String::from_utf8_lossy(&r.stderr).contains("serving MCP on stdio"), "{r:?}");

    let mut child = Command::new(binary())
        .args(["mcp", "--when-closed", "error", "--command-tools"])
        .env("CRAFT_FLAGS", "AI-MCP")
        .env("LIGHTCRAFT_CONFIG_DIR", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: u64, method: &str, params: Value| -> Value {
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    rpc(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "cli-test", "version": "0"}}));
    let tools = rpc(2, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"agent_folders") && names.iter().any(|n| n.starts_with("cmd_")), "{names:?}");
    let r = rpc(3, "tools/call", json!({"name": "agent_folders", "arguments": {}}));
    assert_eq!(r["result"]["structuredContent"]["confined"], json!(false), "{r}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn non_utf8_argument_fails_without_a_panic() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let out = tmp("non-utf8-output.png");
    let _ = std::fs::remove_file(&out);
    let output = Command::new(binary()).arg("render").arg(OsString::from_vec(b"bad-\xff.png".to_vec())).arg("-o").arg(&out).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("argument 2"), "{stderr}");
    assert!(stderr.contains("is not valid Unicode"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(!out.exists());
    assert!(Command::new(binary()).arg("--version").status().unwrap().success());
}

#[cfg(windows)]
#[test]
fn non_unicode_argument_fails_without_a_panic_on_windows() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let out = tmp("non-unicode-output.png");
    let _ = std::fs::remove_file(&out);
    let name: Vec<u16> = "bad-".encode_utf16().chain([0xD800]).chain(".png".encode_utf16()).collect();
    let output = Command::new(binary()).arg("render").arg(OsString::from_wide(&name)).arg("-o").arg(&out).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("argument 2"), "{stderr}");
    assert!(stderr.contains("is not valid Unicode"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(!out.exists());
    assert!(Command::new(binary()).arg("--version").status().unwrap().success());
}

/// Issue #3033: `render` says which quality a file-size limit settled on, and nothing when the limit
/// lowered nothing or there is none.
#[test]
fn render_reports_the_quality_a_size_limit_settled_on() {
    let input = tmp("limit-in.png");
    let img = lightcraft_raster::Rgba8::from_fn(256, 192, |x, y| {
        let n = (x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663);
        [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
    });
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(&input, png).unwrap();
    let out = tmp("limit-out.jpg");
    let render = |extra: &[&str]| {
        let o = Command::new(binary())
            .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--quality", "90"])
            .args(extra)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success(), "{stderr}");
        stderr
    };
    assert!(!render(&[]).contains("JPEG quality"), "no limit, nothing to say");
    let full_kb = std::fs::metadata(&out).unwrap().len() / 1024;
    let roomy = format!("limitKb={}", full_kb * 4);
    assert!(!render(&["--opt", &roomy]).contains("JPEG quality"), "the limit lowered nothing");
    // a quarter, not a half: with a limit the chroma is 4:2:0, which already halves this noise
    let kb = full_kb / 4;
    let tight = format!("limitKb={kb}");
    let said = render(&["--opt", &tight]);
    assert!(said.contains("JPEG quality ") && said.contains(&format!("to fit {kb} KB")), "{said}");
    assert!(std::fs::metadata(&out).unwrap().len() <= kb * 1024);
}

#[test]
fn render_subcommand() {
    let input = tmp("r-in.png");
    gradient_png(&input);
    let plain = tmp("r-plain.png");
    let out = tmp("r-out.jpg");
    let st = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", plain.to_str().unwrap()]).status().unwrap();
    assert!(st.success());
    let st = Command::new(binary())
        .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", "light.exposure=1", "--size", "60"])
        .status()
        .unwrap();
    assert!(st.success());
    let d = lightcraft_codecs::decode(&std::fs::read(&out).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (60, 40));
    let d = lightcraft_codecs::decode(&std::fs::read(&plain).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (120, 80));
    assert!(mean(&out) > mean(&plain) + 10.0);
    // Bad control id fails cleanly.
    let o = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", "nope=1"]).output().unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("unknown control"));
    // Values that parse as f64 but are not finite fail cleanly too.
    for bad in ["light.exposure=inf", "light.exposure=-inf", "light.exposure=NaN", "light.exposure=1e999"] {
        let o = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", bad]).output().unwrap();
        assert!(!o.status.success(), "{bad} must be refused");
        assert!(String::from_utf8_lossy(&o.stderr).contains("not a finite number"), "{bad}");
    }
}

/// Issue #5036: `render DIR` imported the whole folder, exported only the first photo and exited 0.
#[test]
fn render_refuses_a_folder() {
    let dir = tmp("r-dir-in");
    std::fs::create_dir_all(&dir).unwrap();
    gradient_png(&dir.join("a.png"));
    gradient_png(&dir.join("b.png"));
    let out = tmp("r-folder-out.jpg");
    let _ = std::fs::remove_file(&out);
    let o = Command::new(binary()).args(["render", dir.to_str().unwrap(), "-o", out.to_str().unwrap()]).output().unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("is a folder") && err.contains("app.export"), "{err}");
    assert!(!out.exists());
}

/// Issue #1730: `render --settings` took a `.lcpreset` from `preset.export`, ignored its wrapper
/// and rendered the photo unedited.
#[test]
fn render_settings_applies_an_lcpreset_and_refuses_unknown_files() {
    let input = tmp("lcpreset-in.png");
    gradient_png(&input);
    let preset = tmp("bright.lcpreset");
    let (ok, lines, err) = run_cli(
        &[
            "--import",
            input.to_str().unwrap(),
            "develop.set",
            "control=light.exposure",
            "value=1",
            "preset.create",
            "name=Bright",
            "preset.export",
            &format!("path={}", preset.display()),
        ],
        None,
    );
    assert!(ok, "{err}: {lines:?}");
    let plain = tmp("lcpreset-plain.png");
    let st = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", plain.to_str().unwrap()]).status().unwrap();
    assert!(st.success());
    let bright = tmp("lcpreset-bright.png");
    let o = Command::new(binary())
        .args(["render", input.to_str().unwrap(), "-o", bright.to_str().unwrap(), "--settings", preset.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(mean(&bright) > mean(&plain) + 10.0, "the preset's exposure was not applied");

    let other = tmp("other.lcpreset");
    std::fs::write(&other, r#"{"format": "other", "version": 1, "presets": []}"#).unwrap();
    let out = tmp("lcpreset-other.png");
    let o = Command::new(binary())
        .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--settings", other.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!o.status.success(), "an unreadable settings file was accepted");
    assert!(String::from_utf8_lossy(&o.stderr).contains("other.lcpreset"), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!out.exists(), "nothing is written when the settings can't be read");
}

/// Issue #93: `render IMG -o IMG` replaced its own input with the render.
#[test]
fn render_refuses_to_overwrite_its_input() {
    let input = tmp("self-in.png");
    gradient_png(&input);
    let before = std::fs::read(&input).unwrap();
    let dir = input.parent().unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let other_spelling = dir.join("sub/../self-in.png");
    for out in [&input, &other_spelling] {
        let o = Command::new(binary())
            .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", "light.exposure=1"])
            .output()
            .unwrap();
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("never writes over an original"), "{}", String::from_utf8_lossy(&o.stderr));
    }
    assert_eq!(std::fs::read(&input).unwrap(), before, "the input is untouched");
}

#[test]
fn render_export_options() {
    let input = tmp("o-in.png");
    gradient_png(&input);
    let out = tmp("o-out.tif");
    let st = Command::new(binary())
        .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap()])
        .args(["--opt", "shortEdge=40", "--opt", "colorSpace=displayP3", "--opt", "bitDepth=16"])
        .status()
        .unwrap();
    assert!(st.success());
    let d = lightcraft_codecs::decode(&std::fs::read(&out).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (60, 40));
    assert_eq!(d.space.named, Some(lightcraft_codecs::NamedSpace::DisplayP3));
    // original + sidecar named after the output
    let out = tmp("o-copy.png");
    let result = Command::new(binary())
        .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", "light.exposure=1", "--opt", "format=original"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["path"], json!(out));
    assert_eq!(report["sidecars"], json!([out.with_extension("xmp")]));
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&input).unwrap());
    let xmp = std::fs::read_to_string(out.with_extension("xmp")).unwrap();
    assert!(xmp.contains("exposure"), "{xmp}");
    // an option render can't use is refused, not left out of the file
    let out = tmp("o-refused.jpg");
    let _ = std::fs::remove_file(&out);
    for option in ["preset=Web", "conflict=skip"] {
        let o = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--opt", option]).output().unwrap();
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("app.export"), "{option}");
        assert!(!out.exists(), "{option}");
    }
    // unknown extension fails with a hint
    let o = Command::new(binary()).args(["render", input.to_str().unwrap(), "-o", tmp("x.bmp").to_str().unwrap()]).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("unknown extension"));
}

#[test]
fn commands_subcommand_lists_registry() {
    let o = Command::new(binary()).args(["commands", "--json"]).output().unwrap();
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let ids: Vec<&str> = v.as_array().unwrap().iter().filter_map(|c| c["id"].as_str()).collect();
    for id in ["develop.set", "photo.rate", "library.import", "edit.undo", "app.export"] {
        assert!(ids.contains(&id), "{id}");
    }
    let o = Command::new(binary()).arg("controls").output().unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("light.exposure"));
}

#[test]
fn commands_subcommand_lists_commands_sorted_by_id() {
    let o = Command::new(binary()).args(["commands", "--json"]).output().unwrap();
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let cmds = v.as_array().unwrap();
    for c in cmds {
        for field in ["id", "label", "menu", "shortcut", "params", "enabled"] {
            assert!(c.get(field).is_some(), "every command should keep its {field}: {c}");
        }
    }
    let ids: Vec<&str> = cmds.iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids.len(), cmds.len(), "every command should have a string id");
    let unsorted = ids.windows(2).find(|w| w[0] >= w[1]);
    assert!(unsorted.is_none(), "--json should list commands sorted by id, but {unsorted:?} are out of order");

    let o = Command::new(binary()).arg("commands").output().unwrap();
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2 * ids.len(), "each command should take an id line and a params line");
    let listed: Vec<&str> = lines.iter().step_by(2).filter_map(|l| l.split_whitespace().next()).collect();
    assert_eq!(listed, ids, "the text output should list the same commands in the same order as --json");
    assert!(lines.iter().skip(1).step_by(2).all(|l| l.trim_start().starts_with("params:")), "each id line should be followed by its params line");
    for (line, c) in lines.iter().step_by(2).zip(cmds) {
        assert!(line.contains(c["label"].as_str().unwrap()), "{line:?} should show the label of {c}");
        if let Some(sc) = c["shortcut"].as_str() {
            assert!(line.contains(&format!("[{sc}]")), "{line:?} should show the shortcut of {c}");
        }
    }
}

#[test]
fn snapshot_subcommand_renders_the_ui_headlessly() {
    let script = tmp("snap.jsonl");
    let a = tmp("snap-grid.png");
    let b = tmp("snap-export.png");
    std::fs::write(
        &script,
        format!(
            "# comment\n{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({"method": "ui.set", "params": {"view": "photoGrid"}}),
            // (settled: under load a grid shot taken before its thumbnails is darker than the
            // dimmed export dialog over them, and the comparison below fails)
            json!({"method": "ui.settle", "params": {"timeoutMs": 20000}}),
            json!({"method": "ui.screenshot"}),
            json!({"method": "engine.execute", "params": {"command": "dialog.export"}}),
            json!({"method": "ui.settle", "params": {"timeoutMs": 20000}}),
            json!({"method": "ui.screenshot", "params": {"path": b.to_str().unwrap()}}),
        ),
    )
    .unwrap();
    let o = Command::new(binary())
        .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", a.to_str().unwrap(), "--size", "640x400"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let replies: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 6);
    assert!(replies.iter().all(|r| r["ok"] == true), "{replies:?}");
    for (p, dimmed) in [(&a, false), (&b, true)] {
        let d = lightcraft_codecs::decode(&std::fs::read(p).unwrap(), Default::default()).unwrap();
        assert_eq!((d.width, d.height), (640, 400));
        // the export dialog dims everything around it
        assert_eq!(mean(p) < mean(&a) - 2.0, dimmed, "{}", p.display());
    }
    // no script: one settled screenshot, at 2× scale
    let o = Command::new(binary()).args(["snapshot", "-o", a.to_str().unwrap(), "--size", "320x240", "--scale", "2"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let d = lightcraft_codecs::decode(&std::fs::read(&a).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (640, 480));
}

/// Issue #166: a scripted request that fails makes `snapshot` exit non-zero. The failed reply is
/// still printed, the later lines still run, and the final `-o` screenshot is still written.
#[test]
fn snapshot_script_failure_exits_non_zero() {
    let script = tmp("snap-fail.jsonl");
    let out = tmp("snap-fail.png");
    let copies = tmp("snap-fail-copies");
    let _ = std::fs::remove_dir_all(&copies);
    std::fs::create_dir_all(&copies).unwrap();
    std::fs::write(
        &script,
        format!(
            "{}\n{}\n{}\n{}\n",
            json!({"id": 47, "command": "catalog.query"}),
            json!({"method": "ui.set", "params": {"view": "grid"}}), // not a view: `photoGrid`, `detail`, …
            json!({"method": "ui.set", "params": {"view": "photoGrid"}}),
            // no editor can open from here, so no copy is made for one (#7572)
            json!({"method": "engine.execute", "params": {"command": "photo.editInExternal", "params": {"dir": copies.to_string_lossy()}}}),
        ),
    )
    .unwrap();
    let _ = std::fs::remove_file(&out);
    let o = Command::new(binary())
        .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", out.to_str().unwrap(), "--size", "320x200"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "a failed scripted request must fail the run\n{stderr}");
    assert!(stderr.contains("3 scripted request(s) failed"), "{stderr}");
    let replies: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_eq!(replies[0]["id"], 47);
    assert!(replies[0]["error"].as_str().unwrap_or("").contains("engine.execute"));
    assert_eq!(replies[1]["ok"], false);
    assert_eq!(replies[0]["ok"], false, "{replies:?}");
    assert!(replies[1]["error"].as_str().unwrap_or("").contains("grid"), "{replies:?}");
    assert_eq!(replies[2]["ok"], true, "{replies:?}");
    assert_eq!(replies[3]["ok"], false, "{replies:?}");
    assert!(replies[3]["error"].as_str().unwrap_or("").contains("another application"), "{replies:?}");
    assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 0, "{replies:?}");
    // continue-and-report: the final screenshot is still written
    let d = lightcraft_codecs::decode(&std::fs::read(&out).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (320, 200));
}

/// A script line whose `params` is not an object must be an error, never a panic: the
/// `ui.screenshot`-without-a-path branch used to index (`params["path"] = …`) an array and abort
/// the whole script.
#[test]
fn snapshot_script_with_non_object_params_is_an_error() {
    let script = tmp("snap-bad-params.jsonl");
    let out = tmp("snap-bad-params.png");
    std::fs::write(&script, format!("{}\n", json!({"method": "ui.screenshot", "params": [1]}))).unwrap();
    let o = Command::new(binary())
        .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", out.to_str().unwrap(), "--size", "320x200"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "{stderr}");
    assert!(!stderr.contains("panicked"), "a bad `params` must be an error, not a panic: {stderr}");
    assert!(stderr.contains("`params` must be a JSON object"), "{stderr}");
}

#[test]
fn snapshot_ui_zoom_keeps_requested_pixel_dimensions() {
    let script = tmp("snap-ui-zoom.jsonl");
    std::fs::write(&script, format!("{}\n{}\n", json!({"method": "ui.zoomFactor", "params": {"factor": 1.1}}), json!({"method": "ui.inspect"})))
        .unwrap();
    for (size, scale, expected) in [("400x240", "1", (400, 240)), ("345x200", "0.9", (311, 180))] {
        let out = tmp(&format!("snap-ui-zoom-{scale}.png"));
        let o = Command::new(binary())
            .args(["snapshot", "--script", script.to_str().unwrap(), "-o", out.to_str().unwrap(), "--size", size, "--scale", scale])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let replies: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert!(replies.iter().all(|reply| reply["ok"] == true), "{replies:?}");
        assert!(replies[1]["result"]["pixelsPerPoint"].as_f64().unwrap() > scale.parse::<f64>().unwrap());
        let decoded = lightcraft_codecs::decode(&std::fs::read(out).unwrap(), Default::default()).unwrap();
        assert_eq!((decoded.width, decoded.height), expected);
    }
}

/// Headless snapshots default to CPU photo rendering as well as CPU UI rasterization.
#[test]
fn snapshot_defaults_to_cpu_without_gpu_environment_overrides() {
    let script = tmp("default-cpu.jsonl");
    std::fs::write(
        &script,
        format!(
            "{}\n{}\n{}\n",
            json!({"method": "engine.execute", "params": {"command": "app.gpu", "params": {"wait": false}}}),
            json!({"method": "engine.execute", "params": {"command": "app.gpu"}}),
            json!({"method": "ui.screenshot"})
        ),
    )
    .unwrap();
    let image = tmp("default-cpu.png");
    let output = Command::new(binary())
        .env_remove("LIGHTCRAFT_GPU")
        .env_remove("LIGHTCRAFT_GPU_BACKEND")
        .env_remove("WGPU_BACKEND")
        .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", image.to_str().unwrap(), "--size", "480x320"])
        .output()
        .unwrap();
    assert!(output.status.success(), "status {}: {}", output.status, String::from_utf8_lossy(&output.stderr));
    let replies: Vec<Value> = String::from_utf8_lossy(&output.stdout).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(replies.iter().all(|reply| reply["ok"] == true), "{replies:?}");
    // `wait: false` (what the UI sends) still says why the GPU is off: no device is being created
    for gpu in [&replies[0]["result"], &replies[1]["result"]] {
        assert_eq!(gpu["enabled"], false, "{gpu}");
        assert_eq!(gpu["available"], false, "{gpu}");
        assert_eq!(gpu["adapter"], Value::Null, "no device is created: {gpu}");
        assert!(gpu["reason"].as_str().is_some_and(|reason| reason.contains("preference")), "{gpu}");
    }
    let decoded = lightcraft_codecs::decode(&std::fs::read(image).unwrap(), Default::default()).unwrap();
    assert_eq!((decoded.width, decoded.height), (480, 320));
}

/// Issue #136: `app.gpu {enabled: true, wait: false}` answers
/// at once while the device is still being created: enabled, and nothing known yet (`null`), instead
/// of waiting for the driver. It starts creating the device (off the calling thread), so this test
/// touches the GPU driver and skips when the environment turns the GPU off.
#[test]
fn enabling_the_gpu_without_waiting_answers_before_the_device_exists() {
    if std::env::var("LIGHTCRAFT_GPU").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no")) {
        lightcraft_testkit::skip!(Gpu, "LIGHTCRAFT_GPU=0: enabling the GPU starts creating a device");
        return;
    }
    let script = tmp("gpu-starting.jsonl");
    std::fs::write(
        &script,
        format!("{}\n", json!({"method": "engine.execute", "params": {"command": "app.gpu", "params": {"enabled": true, "wait": false}}})),
    )
    .unwrap();
    let image = tmp("gpu-starting.png");
    let output = Command::new(binary())
        .env_remove("LIGHTCRAFT_GPU")
        .env_remove("LIGHTCRAFT_GPU_BACKEND")
        .env_remove("WGPU_BACKEND")
        .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", image.to_str().unwrap(), "--size", "480x320"])
        .output()
        .unwrap();
    assert!(output.status.success(), "status {}: {}", output.status, String::from_utf8_lossy(&output.stderr));
    let replies: Vec<Value> = String::from_utf8_lossy(&output.stdout).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["ok"], true, "{replies:?}");
    let gpu = &replies[0]["result"];
    assert_eq!(gpu["enabled"], true, "{gpu}");
    for field in ["available", "adapter", "reason"] {
        assert_eq!(gpu[field], Value::Null, "{field} is not known while the device is created: {gpu}");
    }
}

/// Issue #136: with the GPU switched off from the environment the UI starts and renders on the CPU,
/// without creating a GPU device (no driver is loaded), and says why.
#[test]
fn snapshot_starts_without_a_gpu() {
    let script = tmp("nogpu.jsonl");
    std::fs::write(
        &script,
        format!(
            "{}\n{}\n{}\n",
            json!({"method": "ui.set", "params": {"view": "photoGrid"}}),
            json!({"method": "engine.execute", "params": {"command": "app.gpu"}}),
            json!({"method": "ui.screenshot"}),
        ),
    )
    .unwrap();
    for (var, value, reason) in [("LIGHTCRAFT_GPU", "0", "LIGHTCRAFT_GPU=0"), ("LIGHTCRAFT_GPU_BACKEND", "off", "LIGHTCRAFT_GPU_BACKEND=off")] {
        let out = tmp(&format!("nogpu-{var}.png"));
        let o = Command::new(binary())
            .env_remove("LIGHTCRAFT_GPU")
            .env_remove("LIGHTCRAFT_GPU_BACKEND")
            .env(var, value)
            .args(["snapshot", "--demo", "--script", script.to_str().unwrap(), "-o", out.to_str().unwrap(), "--size", "480x320"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{var}: {}", String::from_utf8_lossy(&o.stderr));
        let replies: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert!(replies.iter().all(|r| r["ok"] == true), "{replies:?}");
        let gpu = &replies[1]["result"];
        assert_eq!(gpu["available"], false, "{var}: {gpu}");
        assert_eq!(gpu["adapter"], Value::Null, "{var}: no device was created: {gpu}");
        assert!(gpu["reason"].as_str().is_some_and(|r| r.contains(reason)), "{var}: {gpu}");
        let d = lightcraft_codecs::decode(&std::fs::read(&out).unwrap(), Default::default()).unwrap();
        assert_eq!((d.width, d.height), (480, 320));
    }
}

/// Issue #2976: a transparent PNG exported as PNG kept its pixels but lost its alpha (flattened
/// onto white); JPEG still composites onto white.
#[test]
fn transparent_png_export_keeps_its_alpha() {
    let input = tmp("alpha-in.png");
    // 300 × 200, transparent, with an opaque 150 × 100 rectangle in the middle
    let img =
        lightcraft_raster::Rgba8::from_fn(
            300,
            200,
            |x, y| if (75..225).contains(&x) && (50..150).contains(&y) { [200, 40, 30, 255] } else { [0, 0, 0, 0] },
        );
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(&input, png).unwrap();
    let (png_out, jpg_out) = (tmp("alpha-out.png"), tmp("alpha-out.jpg"));
    for out in [&png_out, &jpg_out] {
        let _ = std::fs::remove_file(out);
        let (ok, lines, err) = run_cli(&["--import", input.to_str().unwrap(), "app.export", &format!("path={}", out.display())], None);
        assert!(ok && lines.iter().all(|l| l["ok"] == true), "{err} {lines:?}");
    }

    let d = lightcraft_codecs::decode(&std::fs::read(&png_out).unwrap(), Default::default()).unwrap();
    assert!(d.has_alpha, "the PNG keeps an alpha channel");
    assert_eq!((d.width, d.height), (300, 200));
    let px = d.to_srgb8();
    for (x, y) in [(2, 2), (297, 2), (2, 197), (297, 197), (40, 100)] {
        assert_eq!(px.get(x, y)[3], 0, "transparent at ({x}, {y})");
    }
    let centre = px.get(150, 100);
    assert_eq!(centre[3], 255, "opaque in the rectangle");
    assert!(centre[0].abs_diff(200) <= 2 && centre[1].abs_diff(40) <= 2 && centre[2].abs_diff(30) <= 2, "{centre:?}");
    // the rectangle's edge stays where it was, without a white fringe
    assert_eq!(px.get(74, 100)[3], 0);
    let edge = px.get(75, 100);
    assert_eq!(edge[3], 255);
    assert!(edge[1] < 60, "no white fringe: {edge:?}");

    let j = lightcraft_codecs::decode(&std::fs::read(&jpg_out).unwrap(), Default::default()).unwrap();
    assert!(!j.has_alpha);
    let corner = j.to_srgb8().get(2, 2);
    assert!(corner.iter().take(3).all(|&c| c >= 250), "JPEG composites onto white: {corner:?}");
}

/// A loopback port nothing listens on, for tests that need `--connect` to be refused (#3070).
/// A fixed port is not safe: agents give their apps' control servers ports in 18000–19999 (and
/// 7980 is the default), so a test could reach someone's running app and drive it. The OS hands
/// out a free port for `:0`; the listener is dropped so connecting to it is refused. Another
/// process could bind the port between the drop and the connect. That window is a few
/// milliseconds, and `:0` draws from the OS's ephemeral range (from 32768 on Linux, 49152 on
/// macOS and Windows), where nobody puts a control server (7980, 18000–19999): the standard
/// trade-off for a test that needs a refused connection.
///
/// Within this binary the window is closed: the tests that take an ephemeral port and let it go
/// hold [`ephemeral_ports`], so `denoise-serve` can't start on a port a refused-connection test
/// picked while it runs.
fn unused_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Held by each test that picks an ephemeral port and releases it before use, for the whole test.
fn ephemeral_ports() -> std::sync::MutexGuard<'static, ()> {
    static PORTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // a test that failed while holding it doesn't fail the others
    PORTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn run_cli(args: &[&str], stdin: Option<&str>) -> (bool, Vec<Value>, String) {
    let mut child = Command::new(binary()).arg("run").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    if let Some(text) = stdin {
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    }
    drop(child.stdin.take());
    let o = child.wait_with_output().unwrap();
    let lines = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    (o.status.success(), lines, String::from_utf8_lossy(&o.stderr).to_string())
}

/// `merge` went on with the frames that did import: a bracket with one unreadable file became an
/// HDR of the others, written next to the first file, exit 0.
#[test]
fn merge_refuses_when_a_file_cannot_be_read() {
    let dir = tmp("merge-unreadable");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut frames = Vec::new();
    for (i, dng) in lightcraft_merge::synth::bracket_dngs(240, 160, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let path = dir.join(format!("bracket-{i}.dng"));
        std::fs::write(&path, dng).unwrap();
        frames.push(path.to_string_lossy().into_owned());
    }
    let broken = dir.join("broken.dng");
    std::fs::write(&broken, b"not a DNG").unwrap();
    let listing = || {
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = listing();
    let merge = |files: &[String]| Command::new(binary()).args(["merge", "hdr", "--no-auto-settings"]).args(files).output().unwrap();

    let mut with_broken = frames.clone();
    with_broken.push(broken.to_string_lossy().into_owned());
    let o = merge(&with_broken);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "merged without the unreadable file: {}", String::from_utf8_lossy(&o.stdout));
    assert!(stderr.contains("broken.dng"), "{stderr}");
    assert_eq!(listing(), before, "a refused merge wrote a file");

    // The same frames alone do merge, so the refusal above is about the unreadable file.
    let o = merge(&frames);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(listing().len() > before.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Edit In answers with its copies and `notSaved` when the library can't be saved (#6116), and an export with the photos
/// that failed beside the files it wrote (#6736): the result is printed, and the run stops there and exits non-zero, as
/// for any other command that failed. A stand-in for the app answers.
#[test]
fn run_fails_on_a_result_that_tells_a_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut out = stream.unwrap();
            for line in BufReader::new(out.try_clone().unwrap()).lines().map_while(Result::ok) {
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["params"]["command"].as_str() {
                    Some("photo.editExternal") => json!({"copies": [{"id": 1}], "notSaved": "disk full"}),
                    Some("app.export") => json!({"files": [{"path": "a.jpg"}, {"photo": 2, "file": "b.jpg", "error": "no such file"}]}),
                    _ => json!({}),
                };
                let reply = json!({"id": request["id"], "ok": true, "result": result});
                writeln!(out, "{reply}").unwrap();
            }
        }
    });
    let connect = format!("--connect={addr}");
    for (command, kept) in [("photo.editExternal", "copies"), ("app.export", "files")] {
        let (ok, lines, err) = run_cli(&[&connect, command, "library.info"], None);
        assert!(!ok, "{lines:?}");
        assert_eq!(lines.len(), 1, "stopped: {lines:?} {err}");
        assert!(lines[0]["result"][kept][0].is_object(), "{lines:?}");
    }
    let (ok, lines, err) = run_cli(&[&connect, "library.info"], None);
    assert!(ok, "{lines:?} {err}");
}

/// An export that leaves a photo out answers with the files it wrote and that photo's error (#6819): `run` stops there
/// and `snapshot` goes on, and both exit non-zero. Without a missing original both succeed.
#[test]
fn an_export_that_left_a_photo_out_fails_run_and_snapshot() {
    let base = tmp("partial-export");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let (kept, gone) = (base.join("kept.png"), base.join("gone.png"));
    gradient_png(&kept);
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, 40, (y * 9) as u8, 255]);
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(&gone, png).unwrap();
    let library = base.join("library");
    let library = library.to_str().unwrap();
    let (ok, lines, err) =
        run_cli(&["--library", library, "--import", kept.to_str().unwrap(), "--import", gone.to_str().unwrap(), "catalog.query"], None);
    assert!(ok, "{lines:?} {err}");
    let ids: Vec<Value> = lines[0]["result"]["photos"].as_array().unwrap().iter().map(|p| p["id"].clone()).collect();
    assert_eq!(ids.len(), 2, "{lines:?}");

    let script = base.join("export.jsonl");
    let snapshot = |dir: &str| {
        let export = json!({"ids": ids, "dir": base.join(dir), "longEdge": 16, "format": "png"});
        let request = json!({"method": "engine.execute", "params": {"command": "app.export", "params": export}});
        std::fs::write(&script, format!("{request}\n{}\n", json!({"method": "ui.inspect"}))).unwrap();
        let o = Command::new(binary()).args(["snapshot", "--library", library, "--script", script.to_str().unwrap()]).output().unwrap();
        let replies: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        (o.status.success(), replies, String::from_utf8_lossy(&o.stderr).to_string())
    };
    let run = |dir: &str| {
        let (ids, dir) = (format!("ids={}", json!(ids)), format!("dir={}", base.join(dir).display()));
        run_cli(&["--library", library, "app.export", &ids, &dir, "longEdge=16", "format=png", "library.info"], None)
    };
    let left_out = |reply: &Value| {
        assert_eq!(reply["ok"], true, "{reply}");
        let files = reply["result"]["files"].as_array().unwrap();
        assert_eq!(files.len(), ids.len(), "one entry per photo: {reply}");
        let written = files.iter().filter(|f| f["path"].is_string() && f.get("error").is_none()).count();
        let left_out = files.iter().filter(|f| f["error"].is_string()).count();
        assert_eq!(written + left_out, ids.len(), "every entry is a written file or an error: {reply}");
        left_out
    };

    for (dir, missing) in [("all", 0), ("partial", 1)] {
        if missing > 0 {
            std::fs::remove_file(&gone).unwrap();
        }
        let (ok, replies, err) = snapshot(&format!("snapshot-{dir}"));
        assert_eq!((ok, replies.len()), (missing == 0, 2), "{replies:?} {err}");
        assert_eq!(left_out(&replies[0]), missing, "{replies:?}");
        assert_eq!(replies[1]["ok"], true, "snapshot goes on after the export: {replies:?}");
        let (ok, lines, err) = run(&format!("run-{dir}"));
        assert_eq!((ok, lines.len()), (missing == 0, 2 - missing), "{lines:?} {err}");
        assert_eq!(left_out(&lines[0]), missing, "{lines:?}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// Windows PowerShell 5.1 writes a UTF-8 BOM; `--script` (file and stdin) must accept it.
#[test]
fn run_script_accepts_a_utf8_bom() {
    let text = "\u{feff}{\"command\": \"library.info\", \"params\": {}}\n";
    let script = tmp("bom-steps.jsonl");
    std::fs::write(&script, text).unwrap();
    let (ok, lines, err) = run_cli(&["--demo", "--script", script.to_str().unwrap()], None);
    assert!(ok, "file: {err}");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let (ok, lines, err) = run_cli(&["--demo", "--script", "-"], Some(text));
    assert!(ok, "stdin: {err}");
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn run_script_params_validate_before_any_commands() {
    let path = tmp("run-invalid-params.jsonl");
    let path_str = path.to_str().unwrap();
    for params in [json!([]), json!("invalid"), json!(42), json!(true)] {
        let script = format!("{}\n{}\n", json!({"command": "library.info"}), json!({"command": "develop.reset", "params": params}));
        std::fs::write(&path, &script).unwrap();
        for (source, stdin) in [("-", Some(script.as_str())), (path_str, None)] {
            let (ok, lines, err) = run_cli(&["--script", source], stdin);
            assert!(!ok, "{source}: {params}: {lines:?}");
            assert!(lines.is_empty(), "{source}: {params}: {lines:?}");
            assert!(err.contains(&format!("{source}:2")), "{err}");
            assert!(err.contains("`params` must be a JSON object"), "{err}");
        }
    }
    for script in
        ["{\"command\":\"library.info\"}\n", "{\"command\":\"library.info\",\"params\":null}\n", "{\"command\":\"library.info\",\"params\":{}}\n"]
    {
        let (ok, lines, err) = run_cli(&["--script", "-"], Some(script));
        assert!(ok, "{script}: {err}");
        assert_eq!(lines.len(), 1, "{script}: {lines:?}");
        assert_eq!(lines[0]["ok"], true, "{script}: {lines:?}");
    }
    std::fs::remove_file(path).unwrap();
}

/// Issue #2570: `curve.importPresets` refuses an oversized file, a device and a FIFO instead of reading
/// them whole or waiting on them.
#[test]
fn run_curve_import_refuses_hostile_files_without_hanging() {
    let dir = tmp("curve-import-hostile");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("big.lccurve");
    std::fs::File::create(&big).unwrap().set_len(2 << 20).unwrap();
    let mut paths = vec![big.to_string_lossy().to_string()];
    // A device exists only on unix; extending with an option keeps `paths` mutated on every platform.
    paths.extend(cfg!(unix).then(|| "/dev/zero".to_string()));
    #[cfg(target_os = "linux")]
    {
        let fifo = dir.join("pipe.lccurve");
        if Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            paths.push(fifo.to_string_lossy().to_string());
        } else {
            eprintln!("skipped the FIFO: no mkfifo");
        }
    }
    let script = format!("{}\n", json!({"command": "curve.importPresets", "params": {"paths": paths}}));
    let (ok, lines, err) = run_cli(&["--script", "-"], Some(&script));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ok, "{err}");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["ok"], true, "{lines:?}");
    assert!(lines[0]["result"]["imported"].as_array().is_some_and(Vec::is_empty), "{lines:?}");
    assert_eq!(lines[0]["result"]["failed"].as_array().map(Vec::len), Some(paths.len()), "{lines:?}");
}

#[test]
fn run_failed_import_never_edits_existing_selection() {
    let dir = tmp("failed-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lib = dir.join("library");
    let missing = dir.join("missing.png");
    let empty = dir.join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert!(!missing.exists());
    let lib = lib.to_str().unwrap();
    let (ok, lines, err) = run_cli(&["--demo", "--library", lib, "library.state"], None);
    assert!(ok, "{err}");
    let id = lines[0]["result"]["selection"]["active"].as_u64().unwrap();
    let (ok, _, err) = run_cli(&["--library", lib, "photo.rate", &format!("ids=[{id}]"), "rating=0"], None);
    assert!(ok, "{err}");
    for path in [&missing, &empty] {
        let (ok, lines, err) = run_cli(&["--library", lib, "--import", path.to_str().unwrap(), "photo.rate", "rating=5"], None);
        assert!(!ok, "import unexpectedly succeeded for {}: {lines:?}", path.display());
        assert!(lines.is_empty(), "commands ran: {lines:?}");
        assert!(err.contains("import") && err.contains("no commands were run"), "{err}");
        if path == &missing {
            assert!(err.contains("failed") && err.contains("missing.png"), "{err}");
        }
        let (ok, lines, err) = run_cli(&["--library", lib, "photo.inspect", &format!("id={id}")], None);
        assert!(ok, "{err}");
        assert_eq!(lines[0]["result"]["rating"], 0);
    }
}

#[test]
fn run_partial_import_stops_commands_and_import_targets_remain_usable() {
    let dir = tmp("partial-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("valid.png");
    let broken = dir.join("broken.png");
    gradient_png(&input);
    std::fs::write(&broken, b"not a PNG").unwrap();
    let mixed_lib = dir.join("mixed");
    let mixed_lib = mixed_lib.to_str().unwrap();
    let input = input.to_str().unwrap();
    let (ok, lines, err) = run_cli(&["--demo", "--library", mixed_lib, "catalog.query"], None);
    assert!(ok, "{err}");
    let photos = lines[0]["result"]["photos"].as_array().unwrap();
    let a = photos[0]["id"].as_u64().unwrap();
    let b = photos[1]["id"].as_u64().unwrap();
    let (ok, lines, err) = run_cli(
        &[
            "--library",
            mixed_lib,
            "library.select",
            &format!("ids=[{a},{b}]"),
            &format!("active={a}"),
            "photo.rate",
            &format!("ids=[{a}]"),
            "rating=0",
            "library.state",
        ],
        None,
    );
    assert!(ok, "{err}");
    let selection = lines[2]["result"]["selection"].clone();
    assert_eq!(selection["ids"], json!([a, b]));
    assert_eq!(selection["active"], a);
    let (ok, lines, err) =
        run_cli(&["--library", mixed_lib, "--import", input, "--import", broken.to_str().unwrap(), "photo.rate", "rating=5"], None);
    let (query_ok, after, query_err) =
        run_cli(&["--library", mixed_lib, "library.state", "photo.inspect", &format!("id={a}"), "catalog.query"], None);
    assert!(query_ok, "{query_err}");
    assert_eq!(after[0]["result"]["selection"], selection, "selection changed after partial import");
    assert!(!ok, "partial import unexpectedly succeeded: {lines:?}");
    assert!(lines.is_empty() && err.contains("failed") && err.contains("no commands were run"), "{err}: {lines:?}");
    assert_eq!(after[1]["result"]["rating"], 0);
    assert!(after[2]["result"]["photos"].as_array().unwrap().iter().any(|p| p["fileName"] == "valid.png"));

    let lib = dir.join("duplicates");
    let lib = lib.to_str().unwrap();
    let (ok, lines, err) = run_cli(&["--demo", "--library", lib, "library.state"], None);
    assert!(ok, "{err}");
    let previous = lines[0]["result"]["selection"]["active"].as_u64().unwrap();
    let (ok, lines, err) = run_cli(&["--library", lib, "--import", input, "photo.rate", "rating=4", "library.state"], None);
    assert!(ok, "{err}");
    let id = lines[1]["result"]["selection"]["active"].as_u64().unwrap();
    assert_ne!(id, previous);
    let (ok, _, err) = run_cli(&["--library", lib, "library.select", &format!("ids=[{previous}]"), "photo.rate", "rating=0"], None);
    assert!(ok, "{err}");
    let (ok, _, err) = run_cli(&["--library", lib, "--import", input, "photo.rate", "rating=3"], None);
    assert!(ok, "{err}");
    let (ok, lines, err) = run_cli(&["--library", lib, "photo.inspect", &format!("id={id}"), "photo.inspect", &format!("id={previous}")], None);
    assert!(ok, "{err}");
    assert_eq!(lines[0]["result"]["rating"], 3);
    assert_eq!(lines[1]["result"]["rating"], 0);
}

#[test]
fn run_restored_import_is_selected() {
    let dir = tmp("restored-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("valid.png");
    gradient_png(&input);
    let lib = dir.join("library");
    let (lib, input) = (lib.to_str().unwrap(), input.to_str().unwrap());
    let (ok, lines, err) = run_cli(&["--library", lib, "--import", input, "library.state"], None);
    assert!(ok, "{err}");
    let id = lines[0]["result"]["selection"]["active"].as_u64().unwrap();
    let (ok, _, err) = run_cli(&["--library", lib, "photo.delete"], None);
    assert!(ok, "{err}");
    let (ok, _, err) = run_cli(&["--library", lib, "--import", input, "photo.rate", "rating=4"], None);
    assert!(ok, "{err}");
    let (ok, lines, err) = run_cli(&["--library", lib, "catalog.query"], None);
    assert!(ok, "{err}");
    assert_eq!(lines[0]["result"]["photos"].as_array().unwrap().len(), 1);
    assert_eq!(lines[0]["result"]["photos"][0]["id"], id);
    assert_eq!(lines[0]["result"]["photos"][0]["rating"], 4);
}

#[test]
fn run_same_batch_duplicates_selects_photo_once() {
    let dir = tmp("same-batch-duplicates");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let first = dir.join("first.png");
    let second = dir.join("second.png");
    gradient_png(&first);
    std::fs::copy(&first, &second).unwrap();
    let library = dir.join("library");
    let (ok, lines, err) = run_cli(
        &[
            "--library",
            library.to_str().unwrap(),
            "--import",
            first.to_str().unwrap(),
            "--import",
            second.to_str().unwrap(),
            "photo.rate",
            "rating=4",
            "library.state",
            "catalog.query",
        ],
        None,
    );
    assert!(ok, "{err}");
    let selection = &lines[1]["result"]["selection"];
    let ids = selection["ids"].as_array().unwrap();
    assert_eq!(ids.len(), 1, "same photo selected more than once: {selection}");
    assert_eq!(selection["active"], ids[0]);
    let photos = lines[2]["result"]["photos"].as_array().unwrap();
    assert_eq!(photos.len(), 1);
    assert_eq!(photos[0]["id"], ids[0]);
    assert_eq!(photos[0]["rating"], 4);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn run_mixed_new_and_restored_import_selects_both() {
    let dir = tmp("mixed-restored-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let restored = dir.join("restored.png");
    let new = dir.join("new.png");
    gradient_png(&restored);
    let image = lightcraft_raster::Rgba8::from_fn(120, 80, |x, y| [(x * 2) as u8, (y * 3) as u8, 200, 255]);
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    std::fs::write(&new, png).unwrap();
    let lib = dir.join("library");
    let (lib, restored, new) = (lib.to_str().unwrap(), restored.to_str().unwrap(), new.to_str().unwrap());
    let (ok, lines, err) = run_cli(&["--library", lib, "--import", restored, "library.state"], None);
    assert!(ok, "{err}");
    let restored_id = lines[0]["result"]["selection"]["active"].as_u64().unwrap();
    let (ok, _, err) = run_cli(&["--library", lib, "photo.delete"], None);
    assert!(ok, "{err}");
    let (ok, lines, err) = run_cli(&["--library", lib, "--import", new, "--import", restored, "photo.rate", "rating=4", "library.state"], None);
    assert!(ok, "{err}");
    assert_eq!(lines[1]["result"]["selection"]["ids"].as_array().unwrap().len(), 2);
    let (ok, lines, err) = run_cli(&["--library", lib, "catalog.query"], None);
    assert!(ok, "{err}");
    let photos = lines[0]["result"]["photos"].as_array().unwrap();
    assert_eq!(photos.len(), 2);
    assert!(photos.iter().any(|p| p["id"] == restored_id && p["rating"] == 4));
    assert!(photos.iter().any(|p| p["fileName"] == "new.png" && p["id"] != restored_id && p["rating"] == 4));
}

#[test]
fn run_subcommand_chains_commands_and_persists_a_library() {
    let input = tmp("run-in.png");
    gradient_png(&input);
    let lib = tmp("run-lib");
    let _ = std::fs::remove_dir_all(&lib);
    let out = tmp("run-out.jpg");
    let (lib_s, in_s, out_s) = (lib.to_str().unwrap(), input.to_str().unwrap(), out.to_str().unwrap());
    // import into a library, edit, export, in one invocation
    let (ok, lines, err) = run_cli(
        &[
            "--library",
            lib_s,
            "--import",
            in_s,
            "develop.set",
            "control=light.exposure",
            "value=0.75",
            "app.export",
            &format!("path={out_s}"),
            "width=60",
        ],
        None,
    );
    assert!(ok, "{err}");
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| l["ok"] == true), "{lines:?}");
    assert_eq!(lines[1]["result"]["width"], 60);
    assert!(out.exists());
    // a second invocation sees the saved edit (same file: selected again, not re-imported)
    let (ok, lines, err) = run_cli(&["--library", lib_s, "--import", in_s, "develop.get"], None);
    assert!(ok, "{err}");
    assert_eq!(lines[0]["result"]["light"]["exposure"], 0.75);
    // JSON-lines script from stdin, a failing command stops the run with a non-zero status
    let script = "{\"command\": \"library.info\"}\n# comment\n{\"command\": \"no.such\"}\n{\"command\": \"library.info\"}\n";
    let (ok, lines, _) = run_cli(&["--demo", "--script", "-"], Some(script));
    assert!(!ok);
    assert_eq!(lines.len(), 2, "stopped after the failure: {lines:?}");
    assert_eq!(lines[1]["ok"], false);
    let (ok, lines, _) = run_cli(&["--demo", "--keep-going", "--script", "-"], Some(script));
    assert!(!ok);
    assert_eq!(lines.len(), 3);
    // control-protocol methods work headlessly too; bad usage is reported
    let (ok, lines, _) = run_cli(&["--demo", "engine.commands"], None);
    assert!(ok && lines[0]["result"].as_array().is_some_and(|a| a.len() > 50));
    let (ok, _, err) = run_cli(&["--demo", "x=1"], None);
    assert!(!ok && err.contains("before any command"), "{err}");
}

#[test]
fn devices_are_listed_and_imported_from() {
    let base = tmp("devices");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("CARD/DCIM/100TEST")).unwrap();
    gradient_png(&base.join("CARD/DCIM/100TEST/IMG_0001.png"));
    let o = Command::new(binary()).env("LIGHTCRAFT_DEVICE_ROOTS", &base).args(["run", "--demo", "library.devices"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let line: Value = serde_json::from_slice(o.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    let dev = &line["result"][0];
    assert_eq!(dev["name"], "CARD", "{line}");
    // the import review of its DCIM folder finds the photo
    let dcim = dev["path"].as_str().unwrap().to_string();
    // JSON-escaped: a Windows path has backslashes
    let paths = serde_json::to_string(&[&dcim]).unwrap();
    let o = Command::new(binary()).args(["run", "library.importPreview", &format!("paths={paths}")]).output().unwrap();
    let line: Value = serde_json::from_slice(o.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(line["result"]["candidates"].as_array().map(Vec::len), Some(1), "{line}");
}

/// Issue #99: a library open in one process (here `mcp --library`) is refused by a second one,
/// with who has it and how to drive the running app instead; free again once the first exits.
#[test]
fn a_library_open_in_another_process_is_refused() {
    let lib = tmp("locked-lib");
    let _ = std::fs::remove_dir_all(&lib);
    let lib_s = lib.to_str().unwrap();
    let mut holder =
        Command::new(binary()).args(["mcp", "--library", lib_s]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut err = BufReader::new(holder.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("opened library") {
        line.clear();
        assert!(err.read_line(&mut line).unwrap() > 0, "mcp exited before opening the library");
    }
    let (ok, _, stderr) = run_cli(&["--library", lib_s, "library.info"], None);
    assert!(!ok);
    assert!(stderr.contains("already open in lightcraft-cli") && stderr.contains(&format!("process {}", holder.id())), "{stderr}");
    assert!(stderr.contains("mcp --connect"), "{stderr}");

    // A second stdio connection from the same client may never display stderr (#579).
    // Keep its input open until it replies, just like a client waiting for initialization.
    let mut second = Command::new(binary())
        .args(["mcp", "--library", lib_s, "--compact"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = second.stdin.take().unwrap();
    let init = json!({"jsonrpc":"2.0","method":"initialize","id":"chat-B","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"cli-test","version":"1"}
    }});
    writeln!(input, "{init}").unwrap();
    assert_eq!(super::mcp_shutdown::wait_with_open_input(&mut second).code(), Some(1));
    let out = second.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(&format!("process {}", holder.id())), "{stderr}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("no initialization error: {e}, stderr: {stderr}"));
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], "chat-B");
    assert_eq!(reply["error"]["code"], -32000);
    assert!(reply.get("result").is_none(), "{reply}");
    let why = reply["error"]["message"].as_str().unwrap();
    assert!(why.contains("lightcraft-cli") && why.contains(&format!("process {}", holder.id())), "{why}");
    assert!(why.contains("mcp --connect") && why.contains("--library"), "{why}");
    // A stalled client can keep stdin open without sending anything, stop
    // midway through a frame, or fail to drain a reply larger than its pipe.
    let large = json!({"jsonrpc":"2.0","method":"initialize","id":"x".repeat(800_000)}).to_string() + "\n";
    for request in ["", r#"{"jsonrpc":"2.0","method":"initialize","id":0"#, large.as_str()] {
        let mut stalled = Command::new(binary())
            .args(["mcp", "--library", lib_s])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = stalled.stdin.take().unwrap();
        pipe.write_all(request.as_bytes()).unwrap();
        assert_eq!(super::mcp_shutdown::wait_with_open_input(&mut stalled).code(), Some(1));
        let output = stalled.wait_with_output().unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("process {}", holder.id())));
        if !request.ends_with('\n') {
            assert!(output.stdout.is_empty());
        }
    }
    assert!(!run_cli(&["--library", lib_s, "library.info"], None).0, "the first process must still own the library");

    drop(holder.stdin.take()); // EOF: the server exits and lets go of the library
    assert!(holder.wait().unwrap().success());
    let (ok, lines, stderr) = run_cli(&["--library", lib_s, "library.info"], None);
    assert!(ok, "{stderr}");
    assert_eq!(lines[0]["ok"], true);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #167: when `--connect ADDR` cannot reach the app, the recovery hint must name the port
/// ADDR actually names — following the old fixed "7980" left the retry connecting elsewhere.
#[test]
fn connect_failure_hint_names_the_attempted_port() {
    let _ports = ephemeral_ports();
    let port = unused_port();
    let (ok, _lines, err) = run_cli(&["--connect", &format!("127.0.0.1:{port}"), "ui.inspect"], None);
    assert!(!ok);
    assert!(err.contains(&format!("--control {port}")), "the hint must name the port it tried: {err}");
    assert!(!err.contains("--control 7980"), "{err}");
}

/// Issue #1178: `--connect 7980 ui.inspect` (after `lightcraft --control 7980`) was leaving
/// `7980` unconsumed so it parsed as a command id and produced "unknown command `7980`".
/// A bare port is now taken as `127.0.0.1:<port>`; the same address used with `:port` still
/// works; non-numeric, non-`ADDR`-shaped tokens (e.g. a real command id) keep falling through.
#[test]
fn connect_bare_port_is_treated_as_loopback_port() {
    let _ports = ephemeral_ports();
    let port = unused_port();
    let hint = format!("--control {port}");
    // Bare port: the failure hint names that port.
    let (ok, _lines, err) = run_cli(&["--connect", &port.to_string(), "ui.inspect"], None);
    assert!(!ok);
    assert!(err.contains(&hint), "bare port must reach the hint: {err}");
    assert!(!err.contains("--control 7980"), "{err}");
    // `<host>:<port>` still works (issue #167 case).
    let (ok, _lines, err) = run_cli(&["--connect", &format!("127.0.0.1:{port}"), "ui.inspect"], None);
    assert!(!ok);
    assert!(err.contains(&hint), "{err}");
    // `--connect=<bare-port>` already worked (the `a.starts_with("--connect=")` arm); spot-check
    // the hint matches its port too.
    let (ok, _lines, err) = run_cli(&[&format!("--connect={port}"), "ui.inspect"], None);
    assert!(!ok);
    assert!(err.contains(&hint), "{err}");
}

/// The CLI logs warnings on stderr (#168): with `RUST_LOG=warn` an unknown GPU backend name is
/// reported, and `RUST_LOG=off` silences it. Before, no logger was installed and nothing appeared.
#[test]
fn warnings_are_logged_on_stderr() {
    let input = tmp("log-in.png");
    gradient_png(&input);
    let out = tmp("log-out.jpg");
    let run = |level: &str| {
        let o = Command::new(binary())
            .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap()])
            .env("LIGHTCRAFT_GPU_BACKEND", "bogus")
            .env("RUST_LOG", level)
            .env_remove("LIGHTCRAFT_LOG")
            .env_remove("LIGHTCRAFT_GPU")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success(), "{stderr}");
        stderr
    };
    let warn = run("warn");
    assert!(warn.contains("LIGHTCRAFT_GPU_BACKEND=bogus names no known backend"), "{warn}");
    let off = run("off");
    assert!(!off.contains("names no known backend"), "{off}");
}

#[test]
fn snapshot_rejects_invalid_dimensions_before_creating_an_image() {
    for (index, (size, scale)) in
        [("NaNx100", "1"), ("100x100", "inf"), ("9000x9000", "1"), ("9000x100", "2"), ("100x100", "0.001")].into_iter().enumerate()
    {
        let image = tmp(&format!("invalid-viewport-{index}.png"));
        let output = Command::new(binary()).args(["snapshot", "--size", size, "--scale", scale, "-o"]).arg(&image).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("snapshot: bad --size/--scale"), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(!image.exists());
    }
}

#[test]
fn snapshot_preserves_fractional_scale_rounding() {
    let image = tmp("fractional-scale-rounding.png");
    let output = Command::new(binary())
        .env("LIGHTCRAFT_GPU", "0")
        .args(["snapshot", "--size", "345x200", "--scale", "0.9", "-o"])
        .arg(&image)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let decoded = lightcraft_codecs::decode(&std::fs::read(image).unwrap(), Default::default()).unwrap();
    assert_eq!((decoded.width, decoded.height), (311, 180));
}

/// Snapshot's CPU setting must never replace the desktop preference, including with --library.
#[cfg(target_os = "linux")]
#[test]
fn snapshot_leaves_desktop_gpu_preferences_untouched() {
    let dir = tmp("snapshot-desktop-preferences");
    let library = dir.join("library");
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(&library, true).unwrap();
    drop(session);
    let config = dir.join("config");
    let app_config = config.join("lightcraft");
    std::fs::create_dir_all(&app_config).unwrap();
    let ui_path = app_config.join("ui.json");
    let mut ui = lightcraft_ui_egui::UiState::default();
    ui.settings.gpu = true;
    let saved = serde_json::to_vec_pretty(&ui).unwrap();
    std::fs::write(&ui_path, &saved).unwrap();
    let script = dir.join("preferences.jsonl");
    std::fs::write(
        &script,
        format!("{}\n{}\n", json!({"method": "engine.execute", "params": {"command": "app.gpu"}}), json!({"method": "ui.inspect"})),
    )
    .unwrap();
    for gpu_environment in [None, Some("1")] {
        let image = dir.join(format!("{}.png", gpu_environment.unwrap_or("default")));
        let mut cmd = Command::new(binary());
        cmd.env("XDG_CONFIG_HOME", &config).env_remove("LIGHTCRAFT_GPU").env_remove("LIGHTCRAFT_GPU_BACKEND").env_remove("WGPU_BACKEND");
        if let Some(value) = gpu_environment {
            cmd.env("LIGHTCRAFT_GPU", value);
        }
        let output = cmd
            .args(["snapshot", "--library"])
            .arg(&library)
            .args(["--script"])
            .arg(&script)
            .args(["-o"])
            .arg(&image)
            .args(["--size", "480x320"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let replies: Vec<Value> = String::from_utf8_lossy(&output.stdout).lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert!(replies.iter().all(|reply| reply["ok"] == true), "{replies:?}");
        assert_eq!(replies[0]["result"]["enabled"], false);
        assert_eq!(replies[0]["result"]["available"], false);
        assert_eq!(replies[0]["result"]["adapter"], Value::Null);
        assert_eq!(replies[1]["result"]["ui"]["settings"]["gpu"], false);
        assert_eq!(std::fs::read(&ui_path).unwrap(), saved, "snapshot changed the desktop preferences");
        assert!(std::fs::read_dir(&app_config).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        assert!(image.exists());
    }
}

/// `denoise-serve` serves the selected installed model; a client greets it and gets the CPU's answer for a tile
/// (within half-float rounding on the wire), and a wrong token or a missing token variable is refused.
#[cfg(feature = "denoise")]
#[test]
fn denoise_serve_runs_tiles_for_another_computer() {
    use lightcraft_denoise::manifest::{DenoiserManifest, Domain, Gain};
    use lightcraft_denoise::remote::Remote;
    use lightcraft_denoise::run::TileRunner;
    let models = tmp("denoise-models");
    let _ = std::fs::remove_dir_all(&models);
    let dir = models.join("synthetic");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = DenoiserManifest {
        id: "synthetic".into(),
        name: "Synthetic".into(),
        version: "1".into(),
        licence: Default::default(),
        source: None,
        sha256: None,
        size_bytes: None,
        provenance: "made for a test".into(),
        domain: Domain::BayerToRgb,
        tile: 64,
        overlap: 16,
        gain: Gain::None,
    };
    let onnx = dir.join("model.onnx");
    std::fs::write(&onnx, lightcraft_denoise::synthetic::unet_onnx(64, 8, 2, 7)).unwrap();
    std::fs::write(dir.join("denoise-model.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    std::fs::write(models.join("settings.json"), r#"{"model": "synthetic"}"#).unwrap();
    let sha = lightcraft_denoise::hash::sha256_file(&onnx).unwrap();

    // without its token the server doesn't start
    let o =
        Command::new(binary()).args(["denoise-serve", "--models", models.to_str().unwrap(), "--token-env", "LC_TEST_NO_SUCH_VAR"]).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("LC_TEST_NO_SUCH_VAR"));

    let _ports = ephemeral_ports();
    let port = unused_port();
    let addr = format!("127.0.0.1:{port}");
    let token = "cli-test-token-0123456789";
    let mut child = Command::new(binary())
        .args(["denoise-serve", "--models", models.to_str().unwrap(), "--listen", &addr, "--run-on", "cpu"])
        .env("LIGHTCRAFT_DENOISE_TOKEN", token)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // wait for the banner
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut banner = String::new();
    err.read_line(&mut banner).unwrap();
    assert!(banner.contains("synthetic 1") && banner.contains(&addr), "{banner}");

    let remote = Remote::new(&addr, token, &sha, 64);
    let info = remote.hello().unwrap();
    assert!(info.device.starts_with("CPU"), "{info:?}");
    let (input, _) = lightcraft_denoise::runtime::test_tile(64);
    let got = remote.try_run(&input).unwrap().unwrap();
    let want = lightcraft_denoise::runtime::CpuRunner::load(&onnx, &manifest).unwrap().run(&input).unwrap();
    let scale = want.iter().fold(1e-9f32, |m, v| m.max(v.abs()));
    let worst = want.iter().zip(&got).fold(0f32, |m, (a, b)| m.max((a - b).abs())) / scale;
    assert!(worst < 5e-3, "remote vs local: {worst}");
    assert!(Remote::new(&addr, "a-wrong-token-000000", &sha, 64).hello().is_err());
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&models);
}

/// A small raw with noise in it.
#[cfg(feature = "denoise")]
fn noisy_dng(path: &std::path::Path, cfa: lightcraft_raw::Cfa) {
    use lightcraft_raw::*;
    let (w, h) = (192usize, 160usize);
    let mut seed = 1u32;
    let data = (0..w * h)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            4000 + (seed >> 21) as u16
        })
        .collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Default::default(),
        color: ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..Default::default() },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    std::fs::write(path, write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap();
}

/// `render` has no library to keep AI Denoise's picture in: it uses a temporary folder, and leaves nothing there, also
/// when the output can't be written.
#[cfg(feature = "denoise")]
#[test]
fn render_applies_ai_denoise_and_leaves_no_temporary_files() {
    let (input, temp, config) = (tmp("denoise-render.dng"), tmp("denoise-render-temp"), tmp("denoise-render-config"));
    noisy_dng(&input, lightcraft_raw::Cfa::bayer("RGGB").unwrap());
    std::fs::create_dir_all(&temp).unwrap();
    let render_in = |temp: &std::path::Path, input: &std::path::Path, out: &std::path::Path, amount: &str| {
        Command::new(binary())
            .args(["render", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "--set", &format!("enhance.denoise={amount}")])
            .envs([("TMPDIR", temp), ("TMP", temp), ("TEMP", temp), ("LIGHTCRAFT_CONFIG_DIR", config.as_path())])
            .output()
            .unwrap()
    };
    let render = |input: &std::path::Path, out: &std::path::Path, amount: &str| render_in(&temp, input, out, amount);
    let left = || std::fs::read_dir(&temp).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect::<Vec<_>>();
    let xtrans = tmp("denoise-render-xtrans.dng");
    noisy_dng(&xtrans, lightcraft_raw::Cfa::xtrans());
    for input in [&input, &xtrans] {
        let (plain, clean) = (tmp("denoise-render-plain.png"), tmp("denoise-render-clean.png"));
        for (out, amount) in [(&plain, "0"), (&clean, "100")] {
            let o = render(input, out, amount);
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(o.status.success() && !err.contains("not applied"), "{err}");
        }
        assert_ne!(std::fs::read(&plain).unwrap(), std::fs::read(&clean).unwrap(), "the noise is reduced");
        assert_eq!(left(), Vec::<std::path::PathBuf>::new());
    }
    // a DNG keeps the raw data undeveloped, so there is nothing to denoise or to say
    let o = render(&input, &tmp("denoise-render-copy.dng"), "100");
    assert!(o.status.success() && !String::from_utf8_lossy(&o.stderr).contains("AI Denoise"), "{o:?}");
    // a file the denoiser can't take is written without it, and that is said
    let png = tmp("denoise-render-input.png");
    gradient_png(&png);
    let o = render(&png, &tmp("denoise-render-png.png"), "100");
    assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains("AI Denoise was not applied"), "{o:?}");
    assert_eq!(left(), Vec::<std::path::PathBuf>::new());
    // and one that isn't a raw needs no temporary folder at all
    let o = render_in(&temp.join("missing"), &png, &tmp("denoise-render-no-temp.png"), "100");
    assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains("AI Denoise was not applied"), "{o:?}");
    // a folder is in the way of the output file
    let taken = tmp("denoise-render-taken.png");
    std::fs::create_dir_all(taken.join("x")).unwrap();
    let o = render(&input, &taken, "100");
    assert!(!o.status.success());
    assert!(!String::from_utf8_lossy(&o.stderr).contains("library"), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(left(), Vec::<std::path::PathBuf>::new());
}

/// The folder AI Denoise uses is removed before the output is written, so an output that is to go into that very folder
/// is still there when `render` says it wrote it.
#[cfg(all(unix, feature = "denoise"))]
#[test]
fn render_keeps_an_output_named_inside_its_temporary_folder() {
    let (input, temp, config) = (tmp("denoise-inside.dng"), tmp("denoise-inside-temp"), tmp("denoise-inside-config"));
    noisy_dng(&input, lightcraft_raw::Cfa::bayer("RGGB").unwrap());
    std::fs::create_dir_all(&temp).unwrap();
    // the shell becomes the program, so its process id names the folder
    let o = Command::new("sh")
        .args(["-c", r#"exec "$0" render "$1" -o "$TMPDIR/lightcraft-render-$$-0/out.png" --set enhance.denoise=100"#])
        .args([std::path::Path::new(&binary()), input.as_path()])
        .envs([("TMPDIR", temp.as_path()), ("LIGHTCRAFT_CONFIG_DIR", config.as_path())])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let written: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let path = std::path::Path::new(written["path"].as_str().unwrap());
    assert!(path.starts_with(&temp) && path.is_file(), "{written}");
    let only: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(only, ["out.png"]);
}
