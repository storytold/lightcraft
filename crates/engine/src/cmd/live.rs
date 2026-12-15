//! Photo-movie commands: `live.info`, `live.frame` and `live.saveKeyFrame`.
//! They find a photo's companion movie (`crate::live`), show a frame of it at an exact time, and
//! save the chosen frame as a new photo stacked on the still, with the still's metadata.
//! Scope: the commands and their checks; pairing and ffmpeg are in `crate::live`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, f64_req, photo_id};
use crate::live::{FrameRequest, FrameRunner, NO_FFMPEG, Pair, find_pair};
use crate::{Result, Session};
use lightcraft_catalog::{PhotoId, Source};

/// The photo a call means and its file.
fn target(s: &Session, p: &Value, cmd: &str) -> Result<(PhotoId, PathBuf)> {
    let id = photo_id(p, cmd)?.or(s.active()).ok_or_else(|| bad(cmd, "no photo selected"))?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(cmd, format!("no photo {}", id.0)))?;
    match &photo.source {
        Source::File { path } => Ok((id, PathBuf::from(path))),
        Source::Demo { .. } => Err(bad(cmd, "a generated demo photo has no companion movie")),
    }
}

fn pair_of(still: &Path, cmd: &str) -> Result<Pair> {
    find_pair(still).map_err(|e| bad(cmd, e))
}

fn runner(s: &Session, cmd: &str) -> Result<FrameRunner> {
    crate::live::runner_for(s.live_frames.clone()).ok_or_else(|| bad(cmd, NO_FFMPEG))
}

/// `time` in seconds, checked against the movie's length, as the frame shown then: its number
/// (from 0) and when it starts.
fn time_param(p: &Value, pair: &Pair, cmd: &str) -> Result<(usize, f64)> {
    let t = f64_req(p, "time", cmd)?;
    if !t.is_finite() || t < 0.0 || t > pair.info.duration {
        return Err(bad(cmd, format!("`time` must be from 0 to {:.3} seconds", pair.info.duration)));
    }
    Ok(pair.snap(t))
}

fn info(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "live.info";
    let (id, still) = target(s, p, C)?;
    let ffmpeg = s.live_frames.is_some() || crate::live::locate_ffmpeg().is_some();
    Ok(match find_pair(&still) {
        Ok(pair) => json!({
            "id": id.0,
            "paired": true,
            "movie": pair.movie,
            "verified": pair.verified,
            "contentId": pair.still_id,
            "duration": pair.info.duration,
            "keyTime": pair.info.still_time,
            "frameRate": pair.info.frame_rate,
            "frames": pair.info.frames,
            "frameTimes": pair.info.frame_times,
            "width": pair.info.width,
            "height": pair.info.height,
            "ffmpeg": ffmpeg,
        }),
        Err(reason) => json!({"id": id.0, "paired": false, "reason": reason, "ffmpeg": ffmpeg}),
    })
}

/// A preview of the frame at `time`: a JPEG in the cache folder (named by photo and millisecond,
/// so asking again costs nothing).
fn frame(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "live.frame";
    let (id, still) = target(s, p, C)?;
    let pair = pair_of(&still, C)?;
    let (frame, time) = time_param(p, &pair, C)?;
    let run = runner(s, C)?;
    let out = crate::live::preview_frame(&run, &pair.movie, id.0, time).map_err(|e| bad(C, e))?;
    Ok(json!({"id": id.0, "frame": frame, "time": time, "path": out}))
}

/// The frame at `time` as a lossless PNG carrying the still's metadata (capture time, place,
/// camera), upright and without the still's own orientation tag.
fn frame_png(run: &FrameRunner, pair: &Pair, still: &Path, time: f64) -> std::result::Result<Vec<u8>, String> {
    let tmp = std::env::temp_dir().join(format!("lightcraft-live-save-{}-{}.png", std::process::id(), (time * 1000.0).round() as u64));
    let result = (|| {
        run(&FrameRequest { movie: pair.movie.clone(), seconds: time, out: tmp.clone(), strip_edge: None })?;
        let bytes = std::fs::read(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let decoded = lightcraft_codecs::decode(&bytes, Default::default()).map_err(|e| format!("the frame can't be read: {e}"))?;
        let rgba = decoded.to_srgb8();
        let mut meta = std::fs::read(still).map(|b| lightcraft_meta::extract(&b)).unwrap_or_default();
        meta.orientation = None;
        meta.width = None;
        meta.height = None;
        let exif = lightcraft_meta::write_exif(&meta);
        let em = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&rgba), &em).map_err(|e| format!("the frame can't be saved: {e}"))
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// A path next to the still named `<stem>-Key-<ms>ms.png`, with a number added when taken.
fn key_frame_path(still: &Path, ms: u64) -> PathBuf {
    let dir = still.parent().unwrap_or(Path::new(""));
    let stem = still.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (1..)
        .map(|n| if n == 1 { format!("{stem}-Key-{ms}ms.png") } else { format!("{stem}-Key-{ms}ms-{n}.png") })
        .map(|name| dir.join(name))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{stem}-Key-{ms}ms.png")))
}

/// Save the frame at `time` next to the still, add it to the library and stack it on top.
fn save_key_frame(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "live.saveKeyFrame";
    let (id, still) = target(s, p, C)?;
    let pair = pair_of(&still, C)?;
    let (frame, time) = time_param(p, &pair, C)?;
    let run = runner(s, C)?;
    let png = frame_png(&run, &pair, &still, time).map_err(|e| bad(C, e))?;
    let ms = (time * 1000.0).round() as u64;
    let out = key_frame_path(&still, ms);
    let out_str = out.to_string_lossy().into_owned();
    crate::export::write_file_durable(&out_str, &png).map_err(|e| bad(C, e))?;
    let r = s.execute("library.import", &json!({"paths": [out_str]}))?;
    let Some(new) = r["imported"].get(0).and_then(Value::as_u64) else {
        // the same frame is already in the library: that photo is the answer, and the file just written is an orphan
        let _ = std::fs::remove_file(&out);
        let existing = r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()).or_else(|| r["restored"].get(0).and_then(Value::as_u64));
        return match existing {
            Some(e) => Ok(json!({"id": e, "original": id.0, "frame": frame, "time": time, "duplicate": true})),
            None => Err(bad(C, "the frame could not be added to the library")),
        };
    };
    let _ = s.execute("stack.group", &json!({"ids": [new, id.0], "top": new, "collapsed": false}));
    Ok(json!({"id": new, "original": id.0, "frame": frame, "time": time, "path": out, "duplicate": false}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            read "live.info",
            "Photo Movie Info",
            [],
            None,
            "{id?} → {paired, movie?, verified?, contentId?, duration?, keyTime?, frameRate?, frames?, frameTimes?, width?, height?, reason?, ffmpeg} — finds the movie a phone records beside a photo, as with an iPhone Live Photo (same name next to the still, `IMG_E…` stills use the original's movie) and reads its length, frame rate and the time the camera chose for the still. `verified` says both files name the same identifier; otherwise the pairing rests on the file name. `ffmpeg` says whether frames can be taken",
            super::has_active,
            info
        ),
        cmd!(
            query "live.frame",
            "Show Photo Movie Frame",
            [],
            None,
            "{id?, time} → {id, frame, time, path} — takes the frame shown at `time` seconds (0 to the movie's length; `frame` counts from 0 and `time` is when that frame starts) out of the photo's companion movie and writes a JPEG preview to the cache folder; needs ffmpeg",
            super::has_active,
            frame
        ),
        cmd!(
            "live.saveKeyFrame",
            "Save Photo Movie Frame as Photo",
            [],
            None,
            "{id?, time} → {id, original, frame, time, path?, duplicate} — saves the frame shown at `time` seconds as a lossless PNG next to the still (`<name>-Key-<ms>ms.png`, never overwriting) with the still's capture time, place and camera, adds it to the library and stacks it on top of the still. The frame has the movie's resolution, not the still's. A frame already in the library comes back as `duplicate: true`; needs ffmpeg",
            super::has_active,
            save_key_frame
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = std::env::temp_dir().join(format!("lc-live-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let still = dir.join("IMG_1.HEIC");
        let first = key_frame_path(&still, 1500);
        assert_eq!(first.file_name().and_then(|n| n.to_str()), Some("IMG_1-Key-1500ms.png"));
        std::fs::write(&first, b"x").expect("write");
        assert_eq!(key_frame_path(&still, 1500).file_name().and_then(|n| n.to_str()), Some("IMG_1-Key-1500ms-2.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
