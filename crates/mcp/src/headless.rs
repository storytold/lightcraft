//! An in-process [`Session`] that answers the control-channel methods the MCP tools use, so the
//! MCP server (and the CLI) work without a window.

use std::path::Path;

use lightcraft_engine::Session;
use lightcraft_engine::catalog::PhotoId;
use lightcraft_engine::import::is_supported;
use lightcraft_engine::walk::{self, Limits};
use lightcraft_raster::Rgba8;
use serde_json::{Value, json};

use crate::backend::{Backend, ProgressHook};

use lightcraft_engine::file_access::AutomationRoots;
use std::sync::Arc;

/// Headless backend: a [`Session`] with filesystem hooks.
pub struct Headless {
    pub session: Session,
    progress: Option<ProgressHook>,
    roots: Option<Arc<AutomationRoots>>,
}

impl Drop for Headless {
    /// Snapshot a persistent library on exit (a no-op for in-memory sessions), after any Apple
    /// Photos import still running (`export.addToPhotos {wait: false}`) has ended: the process
    /// must not end in the middle of one, abandoning osascript and the import's result.
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.session.wait_for_photos_imports();
        let _ = self.session.close_library();
    }
}

impl Default for Headless {
    fn default() -> Self {
        // the lens database the desktop app downloaded, when it is there (a headless session never fetches it)
        let mut session = Session::new()
            .with_fs()
            .with_default_denoise_models()
            .with_default_map_cache()
            .with_system_clock()
            .with_default_face_models()
            .with_default_lens_database();
        session.load_immich();
        Self::new(session.with_default_sam3_model().with_default_slide_templates())
    }
}

impl Headless {
    /// Create a headless backend for the supplied session.
    pub fn new(session: Session) -> Self {
        Self { session, progress: None, roots: None }
    }

    /// Confine this backend to `roots`, in the whole process, because worker threads have to obey
    /// them too. A process has one set of roots for good: other roots than those in force are an error.
    pub fn with_automation_roots(self, roots: impl Into<Option<Arc<AutomationRoots>>>) -> Result<Self, String> {
        let roots = roots.into();
        if let Some(r) = &roots
            && !lightcraft_engine::file_access::confine_process(r.clone())
        {
            return Err("this process is already confined to other automation roots".into());
        }
        Ok(self.with_scoped_automation_roots(roots))
    }

    /// The roots of this backend's calls on the calling thread only.
    ///
    /// Not part of the public API. Production hosting uses [`Self::with_automation_roots`], which
    /// confines the whole process. Tests in this crate use this so several sets of roots can run
    /// in one process; a different set cannot replace roots already set for the process.
    pub(crate) fn with_scoped_automation_roots(mut self, roots: impl Into<Option<Arc<AutomationRoots>>>) -> Self {
        self.roots = roots.into();
        self
    }

    /// A headless session with the procedurally generated demo library.
    pub fn demo() -> Self {
        let mut session =
            Session::with_demo().with_fs().with_default_denoise_models().with_default_map_cache().with_system_clock().with_default_face_models();
        session.load_immich();
        Self::new(session.with_default_sam3_model().with_default_slide_templates())
    }

    fn photo_or_active(&self, p: &Value) -> Result<PhotoId, String> {
        match p.get("id").filter(|v| !v.is_null()) {
            // like the desktop app: an `id` that isn't a photo id is an error, not "the active photo"
            Some(v) => v.as_u64().map(PhotoId).ok_or_else(|| "`id` must be a photo id (a whole number)".to_string()),
            None => self.session.active().ok_or_else(|| "no photo (import one or pass `id`)".to_string()),
        }
    }

    /// Render `id` (or the active photo) so its long edge is at most `size` pixels.
    pub fn render(&mut self, p: &Value, default_size: u64) -> Result<Rgba8, String> {
        let id = self.photo_or_active(p)?;
        // (the original is read, or its cached stand-in is used: either is the original's content, so it is asked about first)
        self.session.check_original_readable(id)?;
        let size = p.get("size").or(p.get("longEdge")).and_then(Value::as_u64).unwrap_or(default_size).clamp(16, 16384) as usize;
        Ok(self.session.render_now(id, size, size)?.image)
    }

    /// The UI command `app.export`, emulated with the same parameters as the desktop app
    /// (see `lightcraft_engine::export::ExportOptions::from_json`, plus `ids`, `dir`, `path`).
    /// With `path` and no `format`, the format follows the path's extension.
    fn export(&mut self, p: &Value) -> Result<Value, String> {
        use lightcraft_engine::export::{
            BatchStep, Destination, DestinationMode, ExportFormat, ExportOptions, PublishedBatch, Resize, prepare_batch,
            run_batch_with_history_cancellable,
        };
        let p = &self.session.export_params_or(p, ExportFormat::Png)?;
        // (`dir` is not used when each file goes beside its original, or when an exact `path` is given,
        // which takes precedence over `dir`; so it is not judged then)
        let beside = p.get("destinationMode").and_then(Value::as_str).and_then(DestinationMode::parse) == Some(DestinationMode::SameAsOriginal);
        let exact_path = p.get("path").and_then(Value::as_str).is_some();
        let mut judged = p.clone();
        if (beside || exact_path)
            && let Some(o) = judged.as_object_mut()
        {
            o.remove("dir");
        }
        lightcraft_engine::file_access::check_command("app.export", &judged)?;
        // PNG for a `path` that names no format; `bitDepth` is checked against the format written
        let mut opts = ExportOptions::from_params_or(p, ExportFormat::Png).map_err(|e| e.to_string())?;
        if !ExportOptions::has_size_param(p) {
            opts.resize = Some(Resize::long_edge(3000));
        }
        let exact = p.get("path").and_then(Value::as_str);
        let ids: Vec<_> = match p.get("ids").and_then(Value::as_array) {
            Some(a) => a.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect(),
            // like the desktop app: the selection (in grid order), else the given / active photo
            None if p.get("id").is_none() && self.session.selection.ids.len() > 1 => {
                let sel: std::collections::HashSet<_> = self.session.selection.ids.iter().copied().collect();
                self.session.visible_cloned().into_iter().filter(|id| sel.contains(id)).collect()
            }
            None => vec![self.photo_or_active(p)?],
        };
        let dir = p.get("dir").and_then(Value::as_str).unwrap_or("");
        let write = &mut lightcraft_engine::export::write_file;
        // Add to Apple Photos: refused before anything is written when it can't be done
        let after = self.session.after_export(&opts)?;
        let warning = lightcraft_engine::export::subfolder_album_warning_for(
            &self.session,
            &opts,
            &Destination { dir: dir.to_string(), exact: exact.map(str::to_string) },
            &ids,
        );
        // refused before preparing commits an edit in progress
        Destination { dir: dir.to_string(), exact: exact.map(str::to_string) }.validate_count(ids.len())?;
        let items = prepare_batch(&mut self.session, &ids, &opts)?;
        let total = items.len();
        let stop_on_error = total == 1;
        let mut hook = self.progress.take();
        let mut cancelled = false;
        let PublishedBatch { files, history, .. } = run_batch_with_history_cancellable(
            items,
            &opts,
            &Destination { dir: dir.to_string(), exact: exact.map(str::to_string) },
            write,
            lightcraft_engine::export::Disk::native(),
            stop_on_error,
            &mut |step| {
                let (done, total, name) = match step {
                    BatchStep::Preflight => (0, 0, ""),
                    BatchStep::Photo { done, name } => (done, total, name),
                };
                cancelled = hook.as_mut().is_some_and(|h| !h(done, total, name));
                !cancelled
            },
        );
        // The files are written whatever happens to their History boundaries: a failed save is reported
        // beside the files (`notSaved`), not instead of them.
        let saved = self.session.record_history_exports(history).err();
        if let Some(error) = &saved {
            log::warn!("export: the History boundaries of the written files were not saved: {error}");
        }
        let files = files?;
        if !cancelled && let Some(hook) = hook.as_mut() {
            cancelled = !hook(total, total, "");
        }
        if cancelled {
            return Err("cancelled".into());
        }
        if let Some(error) = lightcraft_engine::export::all_failed(&files) {
            return Err(error);
        }
        // Keep top-level fields for successful exports (back-compat), but don't promote a per-file error.
        let mut out = files.first().filter(|file| file.get("error").is_none()).cloned().unwrap_or_else(|| json!({}));
        if let Some(photos) = after.run(&files, false) {
            out["applePhotos"] = photos;
        }
        out["counts"] = lightcraft_engine::export::counts(&files);
        out["files"] = json!(files);
        if let Some(w) = warning {
            out["warning"] = json!(w);
        }
        if let Some(error) = saved {
            out["notSaved"] = json!(error.to_string());
        }
        Ok(out)
    }
}

impl Backend for Headless {
    /// The tool layer checks paths itself (a folder import drops refused files), so it needs the roots too.
    fn automation_roots(&self) -> Option<Arc<AutomationRoots>> {
        self.roots.clone()
    }

    fn set_progress(&mut self, hook: Option<ProgressHook>) {
        self.progress = hook;
    }

    /// Dispatch a control method to the confined headless session.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let roots = self.roots.clone();
        lightcraft_engine::file_access::confine(roots.as_ref(), || {
            let p = if params.is_null() { json!({}) } else { params };
            match method {
                "engine.execute" | "ui.menu.invoke" | "command" => {
                    let id = p.get("command").or(p.get("id")).and_then(Value::as_str).ok_or("missing `command`")?;
                    let params = p.get("params").cloned().filter(|v| !v.is_null()).unwrap_or(json!({}));
                    if id == "app.export" {
                        return self.export(&params);
                    }
                    // This backend never polls the engine's background Immich job, so the worker
                    // would finish its downloads without ever committing them. The synchronous
                    // path is the one that can complete here.
                    if id == "immich.import" && params.get("background").and_then(Value::as_bool) == Some(true) {
                        return Err(
                            "`background: true` is not supported by the headless backend: omit `background` so the import runs to completion".into(),
                        );
                    }
                    self.session.execute(id, &params).map_err(|e| e.to_string())
                }
                "engine.commands" => {
                    let mut v: Vec<Value> = self.session.commands().into_iter().map(|c| serde_json::to_value(c).unwrap_or_default()).collect();
                    v.push(json!({"id": "app.export", "label": "Export Now", "menu": [], "shortcut": null,
                        "params": "{path?: output file (.jpg/.png/.tif/.webp/.avif/.jxl/.psd/.dng) | dir?, ids?, preset?, format?: jpeg|png|tiff|webp|avif|jxl|psd|dng|original, longEdge?|shortEdge?|width?|height?|megapixels?|percent? (default longEdge 3000; longEdge 0 = full size), fit?: dimensions|widthHeight (with width + height: dimensions fits either orientation, widthHeight limits the width to `width` and the height to `height`), dontEnlarge?, ppi?, quality?: 1..100, jxlLossless?, jxlEffort?: fast|normal, jxlProgressive?, limitKb?, colorSpace?: srgb|displayP3|adobeRgb|proPhoto|rec2020, bitDepth?: 8|10|16|32, hdr? (HDR output for HDR edits: gain map JPEG, PQ AVIF / PNG / JPEG XL, float TIFF), sharpen?: none|screen|matte|glossy, sharpenAmount?: low|standard|high, metadata?: all|allExceptCamera|copyright|none, removeLocation?, filmCameraAsExif?: bool (with metadata all: the film camera and lens as Model and LensModel, the replaced device in lc:scanCamera and lc:scanLens; only for rendered formats: not for original or dng, which copy the source file's own Exif, and not for avif, which has no XMP: its Model and LensModel stay the scanner's; rendereddng is rendered), rights?: {creator?, copyright?, copyrightStatus?: unknown|copyrighted|publicDomain, usageTerms?, copyrightUrl?} (written into the exported files in place of the photos' values; the library is not changed; an empty text leaves the field out; format original leaves the copied file's embedded metadata as it is and writes the override only to the XMP sidecar), naming?, startNumber?, destinationMode?: specificFolder|sameAsOriginal (sameAsOriginal = each photo into its original's folder; `dir` unused), subfolder?, conflict?: unique|overwrite|skip|update, tiffCompression?: none|lzw|zip (default zip; lzw is usually larger and slower than zip, at 16 bit often larger than none: only for software that needs LZW), pngCompression?: none|fast|default|best (default fast; best makes smaller PNG files with identical pixels and takes longer), dngCompression?: lossless|deflate|uncompressed, addToPhotos?: bool (macOS: then add the files written to Apple Photos; outcome in `applePhotos`), photosAlbum?: top-level album name (made when missing), watermark?: literal text | {text?, photoTags?: bool (default false, expands {caption} {title} {copyright} {creator} {date} {filename} {file} per photo even when metadata is omitted), vertical? (upright columns, right to left), size? (text height, 0.005..0.5 of the short edge; default 0.035), opacity? (0..1; 0.7), anchor?: topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight, insetX? (margin from the left/right edge, 0..0.4 of the short edge; 0.025), insetY? (from the top/bottom edge; 0.025), inset? (sets both), rotation?: 0|90|180|270 (degrees clockwise; 0), color? [r,g,b] sRGB, shadow?, image? (graphic drawn instead of the text), imageWidth? (0.01..1 of the photo's width; 0.2)}} — an unknown parameter, an out-of-range watermark size or a value of the wrong kind is an error, not a default",
                        "enabled": self.session.active().is_some()}));
                    Ok(Value::Array(v))
                }
                "ui.render" => {
                    let img = self.render(&p, 1600)?;
                    match p.get("path").and_then(Value::as_str) {
                        Some(path) => {
                            self.session.check_write_target(path)?;
                            write_image(Path::new(path), &img, 92)?;
                            Ok(json!({"path": path, "width": img.width, "height": img.height}))
                        }
                        None => {
                            let bytes = encode_image("png", &img, 92)?;
                            Ok(json!({"width": img.width, "height": img.height, "data": crate::base64::base64_encode(&bytes)}))
                        }
                    }
                }
                "app.export" => self.export(&p),
                m if needs_window(m) => {
                    Err(format!("`{m}` needs the desktop app: start `lightcraft --control 7980` and run the MCP server with `--connect`"))
                }
                other => Err(format!("unknown method `{other}`")),
            }
        })
    }
    fn pump(&mut self) -> bool {
        self.session.start_waiting();
        self.session.has_waiting()
    }

    fn has_ui(&self) -> bool {
        false
    }

    /// What this backend is, for the `initialize` reply a client reads: which access it has, never
    /// where the roots are (the operator's log has those).
    fn describe(&self) -> String {
        match &self.roots {
            Some(r) => {
                let mut parts = vec!["headless".to_string()];
                if r.read_root().is_some() {
                    parts.push("read root set".to_string());
                }
                if r.write_root().is_some() {
                    parts.push("write root set".to_string());
                }
                parts.join(", ")
            }
            None => "headless".into(),
        }
    }
}

/// Whether `method` only the desktop window can answer: the headless session refuses it. The
/// `ui.*` methods it handles itself (`ui.render`, `ui.menu.invoke`) are not among them.
pub(crate) fn needs_window(method: &str) -> bool {
    (method.starts_with("ui.") && !matches!(method, "ui.render" | "ui.menu.invoke")) || method == "app.quit"
}

/// Expand folders (recursively, sorted; bounded, see `lightcraft_engine::walk`) into photo files
/// and make paths absolute. Folders take the extensions `library.import` takes
/// (`lightcraft_engine::import::EXTENSIONS`), so the two can't drift apart (issue #1080).
pub fn expand_paths(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            out.extend(walk::files_in(path, None, Limits::default(), is_supported).files.iter().map(|f| absolute(f)));
        } else {
            // Explicit files are kept even with unknown extensions (the probe decides).
            out.push(absolute(path));
        }
    }
    out
}

/// Expand MCP startup inputs, returning the files and warnings for partial folder scans.
/// An unreadable input folder prevents startup. An incomplete scan requires a file from an
/// explicit input or a folder listing.
pub fn expand_startup_paths(paths: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    for input in paths {
        let path = Path::new(input);
        let is_dir = match path.metadata() {
            Ok(metadata) => metadata.is_dir(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(format!("cannot access {input}: {e}")),
        };
        if !is_dir {
            files.push(absolute(path));
            continue;
        }
        let mut root_readable = false;
        let mut incomplete = false;
        let walked = walk::files_in_noting(path, None, Limits::default(), is_supported, &mut |folder, entries, complete, _| {
            root_readable |= folder == path && (complete || !entries.is_empty());
            incomplete |= !complete;
            true
        });
        // A complete empty listing is readable; a refused or wholly failed listing is not.
        if !root_readable {
            return Err(format!("cannot read folder {input}"));
        }
        if walked.unreadable != 0 {
            warnings.push(format!("could not read {} subfolder(s) in {input}", walked.unreadable));
        }
        if walked.inaccessible != 0 {
            warnings.push(format!("could not read {} link target(s) in {input}", walked.inaccessible));
        }
        if walked.truncated {
            warnings.push(format!("folder scan reached its limit in {input}"));
        } else if incomplete && walked.inaccessible == 0 {
            warnings.push(format!("could not read every directory entry in {input}"));
        }
        files.extend(walked.files.iter().map(|f| absolute(f)));
    }
    if !warnings.is_empty() && !files.iter().any(|file| Path::new(file).is_file()) {
        return Err(format!("folder scan was incomplete and found no photos ({})", warnings.join(". ")));
    }
    Ok((files, warnings))
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().into_owned()
}

/// Encode by extension: `.png` (default), `.jpg`/`.jpeg` (quality), `.tif`/`.tiff`, `.webp` (lossless),
/// `.avif`, `.jxl` — via the shared export encoder (embeds an sRGB profile).
pub fn encode_image(ext: &str, img: &Rgba8, quality: u8) -> Result<Vec<u8>, String> {
    use lightcraft_engine::export::{ExportFormat, ExportOptions};
    let format = ExportFormat::parse(ext).unwrap_or(ExportFormat::Png);
    lightcraft_engine::export::encode_image(img, &ExportOptions { format, quality: quality.clamp(1, 100), ..Default::default() })
}

/// Encode by the path's extension and write the file.
pub fn write_image(path: &Path, img: &Rgba8, quality: u8) -> Result<(), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let bytes = encode_image(&ext, img, quality)?;
    lightcraft_engine::export::write_file(&path.to_string_lossy(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A headless session reads the lens database the desktop app downloaded, as the desktop does (the same raw gets
    /// the same profile everywhere), but never fetches it by itself.
    #[test]
    fn a_headless_session_reads_the_downloaded_lens_database() {
        let h = Headless::default();
        assert_eq!(lightcraft_engine::lens_profiles::host_dir(), lightcraft_engine::lensfun_download::default_dir());
        assert!(!h.session.lens_auto_download, "selecting it is not permission to download it");
    }

    #[test]
    fn folder_discovery_matches_engine_extensions() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-discovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("trip").join("day2"); // not "trip/day2": discovery yields the platform's separator
        std::fs::create_dir_all(&nested).unwrap();
        let mut expected = Vec::new();
        for ext in lightcraft_engine::import::EXTENSIONS {
            for (folder, name) in [(&dir, format!("lower.{ext}")), (&nested, format!("upper.{}", ext.to_ascii_uppercase()))] {
                let path = folder.join(name);
                std::fs::write(&path, b"discovery only, not a decoded photo").unwrap();
                expected.push(path.to_string_lossy().into_owned());
            }
        }
        std::fs::write(nested.join("notes.txt"), b"not a photo").unwrap();
        let mut found = expand_paths(&[dir.to_string_lossy().into_owned()]);
        expected.sort();
        found.sort();
        assert_eq!(found, expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Headless sessions look for the SAM 3 model where the desktop app does, and `segment.model.status` reports it (issue #619).
    #[test]
    fn headless_sessions_get_the_sam3_model_folder() {
        let dir = lightcraft_engine::config::default_sam3_dir();
        assert_eq!(Headless::default().session.segmenter.dir, dir);
        assert_eq!(Headless::demo().session.segmenter.dir, dir);
        let dir = std::env::temp_dir().join("lc-mcp-sam3-dir");
        let mut session = Session::new();
        session.segmenter.dir = Some(dir.clone());
        let mut h = Headless::new(session);
        let r = h.call("engine.execute", json!({"command": "segment.model.status", "params": {}})).unwrap();
        assert_eq!(r["dir"], json!(dir.display().to_string()), "{r}");
    }

    /// `--import <folder>` picks up every extension `library.import` takes, HEIC included (issue #1080).
    #[test]
    fn expand_paths_takes_the_engine_extensions() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-expand-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for e in lightcraft_engine::import::EXTENSIONS {
            std::fs::write(dir.join(format!("a.{e}")), b"x").unwrap();
        }
        std::fs::write(dir.join("B.HEIC"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let found = expand_paths(&[dir.to_string_lossy().to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
        let ext = |f: &String| Path::new(f).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let mut got: Vec<String> = found.iter().map(ext).collect();
        got.sort();
        let mut want: Vec<String> = lightcraft_engine::import::EXTENSIONS.iter().map(|e| e.to_string()).chain(["HEIC".to_string()]).collect();
        want.sort();
        assert_eq!(got, want);
    }

    #[cfg(unix)]
    #[test]
    fn startup_requires_a_candidate_when_a_folder_scan_is_incomplete() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-startup-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("photos");
        std::fs::create_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink("loop", folder.join("loop")).unwrap();
        let dangling = folder.join("dangling.jpg");
        std::os::unix::fs::symlink("missing.jpg", &dangling).unwrap();
        let dangling = absolute(&dangling);
        let mut inputs = vec![absolute(&dir.join("missing.jpg"))];
        let (paths, warnings) = expand_startup_paths(&inputs).unwrap();
        assert_eq!(paths, inputs);
        assert!(warnings.is_empty());

        inputs.push(absolute(&folder));
        let error = expand_startup_paths(&inputs).unwrap_err();
        assert!(error.contains("folder scan was incomplete and found no photos"), "{error}");

        let file = dir.join("explicit.jpg");
        std::fs::write(&file, b"x").unwrap();
        inputs.push(absolute(&file));
        let (paths, warnings) = expand_startup_paths(&inputs).unwrap();
        assert_eq!(paths, [inputs[0].as_str(), dangling.as_str(), inputs[2].as_str()]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("could not read 1 link target(s)"), "{warnings:?}");

        let discovered = folder.join("real.jpg");
        std::fs::write(&discovered, b"x").unwrap();
        let (paths, discovered_warnings) = expand_startup_paths(&inputs[..2]).unwrap();
        assert_eq!(paths, [inputs[0].clone(), dangling, absolute(&discovered)]);
        assert_eq!(discovered_warnings, warnings);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A headless session stamps imports and edits with the system clock, not the engine's fixed test clock.
    #[test]
    fn headless_uses_the_system_clock() {
        const FIXED: &str = "2026-09-30T12:00:00";
        assert_ne!((Headless::default().session.clock)(), FIXED);
        assert_ne!((Headless::demo().session.clock)(), FIXED);
    }

    /// A background Immich import would never be polled to its catalog commit here, so it is
    /// refused with the synchronous alternative instead of being abandoned mid-run.
    #[test]
    fn a_background_immich_import_is_refused_with_guidance() {
        let mut h = Headless::new(Session::new());
        let e = h.call("engine.execute", json!({"command": "immich.import", "params": {"ids": ["a1"], "background": true}})).unwrap_err();
        assert!(e.contains("omit `background`"), "{e}");
        // the ordinary synchronous contract is untouched
        let e = h.call("engine.execute", json!({"command": "immich.import", "params": {"ids": ["a1"]}})).unwrap_err();
        assert!(!e.contains("background"), "{e}");
    }

    /// `app.export` without `ids` exports the selection (as the desktop app does), else the active photo.
    #[test]
    fn export_follows_the_selection() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": ids}})).unwrap();
        let r = h
            .call("engine.execute", json!({"command": "app.export", "params": {"dir": dir.to_string_lossy(), "longEdge": 64, "format": "png"}}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(3), "{r}");
        // one photo selected: that one
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]]}})).unwrap();
        let r = h
            .call("engine.execute", json!({"command": "app.export", "params": {"dir": dir.to_string_lossy(), "longEdge": 64, "format": "png"}}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_can_be_cancelled_during_headless_preflight() {
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        let path = std::env::temp_dir().join(format!("lc-mcp-cancel-update-{}.jpg", std::process::id()));
        h.set_progress(Some(Box::new(|done, total, name| {
            assert_eq!((done, total, name), (0, 0, ""));
            false
        })));
        let params = json!({"ids": [id], "path": path, "conflict": "update", "longEdge": 64});
        assert_eq!(h.call("engine.execute", json!({"command": "app.export", "params": params})), Err("cancelled".into()));
        assert!(!path.exists());
    }

    /// The `export` tool's `id` selects the photo, but one that is already the only photo selected is not selected again:
    /// that would commit its edit in progress, and an export refused after it must leave the edit open.
    #[test]
    fn an_export_refused_after_its_id_was_checked_leaves_the_drag_open() {
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]], "active": ids[0]}})).unwrap();
        h.call("engine.execute", json!({"command": "develop.beginInteraction", "params": {"label": "Exposure"}})).unwrap();
        h.call("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1}})).unwrap();
        let path = std::env::temp_dir().join(format!("lc-mcp-export-refused-{}.png", std::process::id()));
        // one file for two photos: refused before anything is prepared
        let args = json!({"id": ids[0], "ids": ids, "path": path.to_string_lossy()});
        assert!(crate::call_tool(&mut h, "export", &args).is_error);
        assert!(h.session.interaction_serial().is_some(), "the drag is still open");
        // another photo is selected first, which ends the drag
        let other = json!({"id": ids[1], "ids": ids, "path": path.to_string_lossy()});
        assert!(crate::call_tool(&mut h, "export", &other).is_error);
        assert!(h.session.interaction_serial().is_none(), "moving to another photo commits it");
    }

    /// `ui.render` with an `id` that is not a photo id is refused (as the desktop app does), not answered with the active photo.
    #[test]
    fn render_refuses_an_id_that_is_not_a_photo_id() {
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": [id], "active": id}})).unwrap();
        // there is an active photo, so the refusals below are about `id`
        h.call("ui.render", json!({"size": 32})).unwrap();
        for bad in [json!(id.to_string()), json!(7.5), json!(-1)] {
            let e = h.call("ui.render", json!({"id": bad, "size": 32})).unwrap_err();
            assert!(e.contains("`id`"), "{bad}: {e}");
        }
        // no `id` and a null one still mean the active photo
        h.call("ui.render", json!({"id": null, "size": 32})).unwrap();
    }

    /// Issue #4714: a missing original in a headless export is reported per file, and later photos still export.
    #[test]
    fn a_missing_original_does_not_stop_a_headless_batch_export() {
        let base = std::env::temp_dir().join(format!("lc-mcp-missing-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (source, output) = (base.join("source"), base.join("output"));
        std::fs::create_dir_all(&source).unwrap();

        let mut h = Headless::demo();
        let mut ids = Vec::new();
        for (i, name) in ["missing.png", "before.png", "after.png"].into_iter().enumerate() {
            let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[20 + i as u8, 3, 9, 255]; 64] };
            let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
            let path = source.join(name);
            std::fs::write(&path, &png).unwrap();
            let r = crate::call_tool(&mut h, "import", &json!({"paths": [path.to_string_lossy()]}));
            assert!(!r.is_error, "{r:?}");
            ids.push(h.session.catalog.photos().find(|p| p.file_name == name).unwrap().id.0);
        }
        std::fs::remove_file(source.join("missing.png")).unwrap();

        let r = h.call("app.export", json!({"ids": ids, "dir": output.to_string_lossy(), "longEdge": 32, "format": "png"})).unwrap();
        let files = r["files"].as_array().unwrap();
        assert_eq!(files.len(), 3, "{r}");
        assert!(files[0]["error"].as_str().is_some_and(|e| e.contains("missing.png")), "{r}");
        assert!(r.get("error").is_none(), "{r}");
        assert!(output.join("before.png").is_file(), "{r}");
        assert!(output.join("after.png").is_file(), "{r}");

        // A batch counts that step as failed and stops there, with the files in its result (issue #6819).
        let export = json!({"id": "app.export", "params": {"ids": ids, "dir": output.to_string_lossy(), "longEdge": 32, "format": "png"}});
        let r = crate::call_tool(&mut h, "command_batch", &json!({"steps": [export, {"id": "library.info"}]}));
        assert!(r.is_error);
        let v = r.structured.expect("counts");
        assert_eq!((&v["completed"], &v["failed"]), (&json!(0), &json!(1)), "{v}");
        assert_eq!(v["results"].as_array().map(Vec::len), Some(1), "stopped: {v}");
        assert_eq!(v["results"][0]["ok"], true, "{v}");
        assert_eq!(v["results"][0]["result"]["files"].as_array().map(Vec::len), Some(3), "{v}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue #5413: a batch where every photo fails writes nothing, and the request is an error (an `isError` tool
    /// result, `ok: false` in the CLI), not a success whose files are all errors.
    #[test]
    fn a_headless_batch_export_where_every_photo_fails_is_an_error() {
        let base = std::env::temp_dir().join(format!("lc-mcp-all-failed-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (source, output) = (base.join("source"), base.join("output"));
        std::fs::create_dir_all(&source).unwrap();
        let mut h = Headless::demo();
        let mut ids = Vec::new();
        for (i, name) in ["one.png", "two.png"].into_iter().enumerate() {
            let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[20 + i as u8, 3, 9, 255]; 64] };
            let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
            let path = source.join(name);
            std::fs::write(&path, &png).unwrap();
            let r = crate::call_tool(&mut h, "import", &json!({"paths": [path.to_string_lossy()]}));
            assert!(!r.is_error, "{r:?}");
            ids.push(h.session.catalog.photos().find(|p| p.file_name == name).unwrap().id.0);
            std::fs::remove_file(&path).unwrap();
        }

        let r = h.call("app.export", json!({"ids": ids, "dir": output.to_string_lossy(), "longEdge": 32, "format": "png"}));
        let e = r.expect_err("every photo failed");
        assert!(e.contains("failed (2)") && e.contains("one.png"), "{e}");
        assert!(!output.join("one.png").exists() && !output.join("two.png").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// `{album}` in the subfolder is empty outside an album view: the result says so, and files go
    /// straight into the folder; inside an album they go into its subfolder.
    #[test]
    fn export_subfolder_album_warns_outside_an_album() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-album-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        let export = |h: &mut Headless| {
            let params = json!({"dir": dir.to_string_lossy(), "ids": [id], "longEdge": 32, "format": "png", "subfolder": "{album}"});
            h.call("engine.execute", json!({"command": "app.export", "params": params})).unwrap()
        };
        let r = export(&mut h);
        assert!(r["warning"].is_string(), "{r}");
        let file = Path::new(r["files"][0]["path"].as_str().unwrap()).to_path_buf();
        assert_eq!(file.parent(), Some(dir.as_path()), "{r}");

        let album = h.call("engine.execute", json!({"command": "album.create", "params": {"name": "Best"}})).unwrap()["id"].as_u64().unwrap();
        h.call("engine.execute", json!({"command": "album.addPhotos", "params": {"id": album, "ids": [id]}})).unwrap();
        h.call("engine.execute", json!({"command": "library.source", "params": {"kind": "album", "id": album}})).unwrap();
        let r = export(&mut h);
        assert!(r.get("warning").is_none(), "{r}");
        let file = Path::new(r["files"][0]["path"].as_str().unwrap()).to_path_buf();
        assert_ne!(file.parent(), Some(dir.as_path()), "{r}");
        assert!(file.starts_with(&dir), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The export file-name template takes the Rename Photos tokens.
    #[test]
    fn export_naming_tokens() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-naming-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        for (id, title) in ids.iter().zip(["Harbour", "Hills"]) {
            h.call("engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [id], "title": title}})).unwrap();
            h.call("engine.execute", json!({"command": "photo.rate", "params": {"ids": [id], "rating": 4}})).unwrap();
        }
        let params = json!({"dir": dir.to_string_lossy(), "ids": ids, "longEdge": 32, "format": "png", "naming": "{title}_{rating}star_{seq:2}", "startNumber": 5});
        let r = h.call("engine.execute", json!({"command": "app.export", "params": params})).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, ["Harbour_4star_05.png", "Hills_4star_06.png"], "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
