//! Photo movies: finding a still's companion movie (an iPhone's Live Photo) and taking frames out of it.
//! The movie sits next to the still with the same name (`IMG_1234.HEIC` + `IMG_1234.MOV`, or
//! `IMG_E1234` for the edited still) and shares its content identifier. Frames come from an
//! injectable [`FrameRunner`]; the real one runs `ffmpeg`, which must be installed (native only).
//! Scope: the file-system and process side; the commands are in `cmd/live.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lightcraft_codecs::live::{LiveVideo, read_live_video};

/// A still and the movie that belongs to it.
#[derive(Clone, Debug)]
pub struct Pair {
    pub movie: PathBuf,
    pub info: LiveVideo,
    /// The still's content identifier, when its Exif names one.
    pub still_id: Option<String>,
    /// Both sides name an identifier and it is the same one. Otherwise the pairing rests on the
    /// file name alone (a copy of the files that lost the metadata, or a tool that rewrote it).
    pub verified: bool,
}

/// One frame, or every frame, to take out of a movie.
#[derive(Clone, Debug)]
pub struct FrameRequest {
    pub movie: PathBuf,
    /// Seconds from the start of the movie (not used for a strip).
    pub seconds: f64,
    /// Where to write it; the extension (`.png`, `.jpg`) picks the format. For a strip, a numbered
    /// pattern (`…/%04d.jpg`): frame 0 is `0000.jpg`.
    pub out: PathBuf,
    /// Every frame, in the order they are shown, scaled to fit this many pixels on the long side.
    pub strip_edge: Option<u32>,
}

/// Takes one frame out of a movie and writes it to `out`.
pub type FrameRunner = Arc<dyn Fn(&FrameRequest) -> Result<(), String> + Send + Sync>;

/// Longest a single frame may take to extract.
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);

impl Pair {
    /// The frame shown at `seconds` (the last one that starts at or before it; the first one before
    /// the movie starts, the last one after it ends) and when it starts.
    pub fn snap(&self, seconds: f64) -> (usize, f64) {
        let times = &self.info.frame_times;
        if times.is_empty() {
            return (0, seconds.max(0.0));
        }
        let index = times.partition_point(|t| *t <= seconds + 1e-6).saturating_sub(1);
        (index, times[index])
    }
}

/// The names a movie beside `still` may have, as lower-case stems: the still's own, and for an
/// edited still (`IMG_E1234`) the original's (`IMG_1234`), whose movie the edit kept.
fn movie_stems(still: &Path) -> Vec<String> {
    let Some(stem) = still.file_stem().map(|s| s.to_string_lossy().to_lowercase()) else { return Vec::new() };
    let mut stems = vec![stem.clone()];
    if let Some(rest) = stem.strip_prefix("img_e") {
        stems.push(format!("img_{rest}"));
    }
    stems
}

/// The companion movie of `still`, or why there is none.
pub fn find_pair(still: &Path) -> Result<Pair, String> {
    let dir = still.parent().ok_or_else(|| "the photo has no folder".to_string())?;
    let stems = movie_stems(still);
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let is_mov = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mov"));
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_lowercase());
            is_mov && stem.is_some_and(|s| stems.contains(&s))
        })
        .collect();
    // the still's own name first
    candidates.sort_by_key(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).is_none_or(|s| s != stems[0]));
    if candidates.is_empty() {
        return Err("no movie with the same name sits next to this photo".into());
    }
    let still_id = std::fs::read(still).ok().and_then(|bytes| lightcraft_meta::live::content_identifier(&bytes));
    let mut unrelated = false;
    for movie in candidates {
        let Some(info) = std::fs::File::open(&movie).ok().and_then(read_live_video) else { continue };
        let verified = matches!((&still_id, &info.content_id), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
        let conflicting = matches!((&still_id, &info.content_id), (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b));
        if conflicting {
            unrelated = true;
            continue;
        }
        return Ok(Pair { movie, info, still_id, verified });
    }
    Err(if unrelated { "the movie with this name belongs to a different photo" } else { "the movie next to this photo can't be read" }.into())
}

/// How far before a frame's start the seek lands, so the rounded seek time never skips past it.
const SEEK_BIAS: f64 = 0.002;

/// ffmpeg's arguments for one frame or a strip of them: no audio, rotated upright by the movie's
/// own orientation. One frame is an accurate seek (the frames before it are decoded and dropped);
/// a strip decodes the movie once and writes every frame it shows.
pub fn ffmpeg_args(req: &FrameRequest) -> Vec<String> {
    let mut args: Vec<String> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"].map(String::from).to_vec();
    if req.strip_edge.is_none() {
        args.push("-ss".into());
        args.push(format!("{:.4}", (req.seconds - SEEK_BIAS).max(0.0)));
    }
    args.push("-i".into());
    args.push(req.movie.to_string_lossy().into_owned());
    args.extend(["-an", "-sn"].map(String::from));
    match req.strip_edge {
        Some(edge) => {
            args.extend(["-vf".to_string(), format!("scale={edge}:{edge}:force_original_aspect_ratio=decrease")]);
            args.extend(["-fps_mode", "passthrough", "-start_number", "0"].map(String::from));
        }
        None => args.extend(["-frames:v", "1"].map(String::from)),
    }
    if req.out.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")) {
        args.extend(["-q:v", if req.strip_edge.is_some() { "4" } else { "3" }].map(String::from));
    }
    args.push(req.out.to_string_lossy().into_owned());
    args
}

/// Where ffmpeg is installed: `LIGHTCRAFT_FFMPEG`, then the places a desktop app launched from
/// the Finder or a menu still finds (its search path is short and misses Homebrew), then `PATH`.
pub fn locate_ffmpeg() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let fixed = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin", "/usr/bin"].map(|d| Path::new(d).join(name));
    let env = std::env::var_os("LIGHTCRAFT_FFMPEG").map(PathBuf::from);
    let on_path: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).map(|d| d.join(name)).collect()).unwrap_or_default();
    env.into_iter().chain(fixed).chain(on_path).find(|p| p.is_file())
}

/// The real runner, or `None` when ffmpeg isn't installed.
pub fn ffmpeg_runner() -> Option<FrameRunner> {
    let exe = locate_ffmpeg()?;
    Some(Arc::new(move |req: &FrameRequest| run_ffmpeg(&exe, req)))
}

fn run_ffmpeg(exe: &Path, req: &FrameRequest) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    if req.strip_edge.is_none() {
        let _ = std::fs::remove_file(&req.out);
    }
    let mut child = Command::new(exe)
        .args(ffmpeg_args(req))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start ffmpeg ({}): {e}", exe.display()))?;
    let mut stderr = child.stderr.take();
    let reader = std::thread::Builder::new().name("ffmpeg-stderr".into()).spawn(move || {
        let mut text = String::new();
        if let Some(r) = stderr.as_mut() {
            let mut buf = Vec::new();
            let _ = r.take(64 * 1024).read_to_end(&mut buf);
            text = String::from_utf8_lossy(&buf).into_owned();
        }
        text
    });
    let deadline = Instant::now() + FRAME_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ffmpeg took too long and was stopped".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("ffmpeg: {e}"));
            }
        }
    };
    let said = reader.ok().and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() {
        let why = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it stopped without saying why");
        return Err(format!("ffmpeg failed: {why}"));
    }
    let wrote = if req.strip_edge.is_some() { strip_frame_path(req.out.parent().unwrap_or(Path::new("")), 0).is_file() } else { req.out.is_file() };
    if wrote { Ok(()) } else { Err("the movie has no frame at that time".into()) }
}

/// Preview frames kept in the cache folder before it is emptied.
const MAX_CACHED_FRAMES: usize = 96;

/// Longest side, in pixels, of the frames in a strip.
pub const STRIP_EDGE: u32 = 1024;

/// Strips kept in the cache folder, newest first.
const KEPT_STRIPS: usize = 5;

/// The cache folder of a movie's strip: named by the movie's path, size and modification time, so a
/// changed movie gets a new one.
pub fn strip_dir(movie: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(movie).ok();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    movie.hash(&mut h);
    meta.as_ref().map(|m| m.len()).hash(&mut h);
    meta.and_then(|m| m.modified().ok()).hash(&mut h);
    std::env::temp_dir().join("lightcraft-live").join(format!("strip-{:016x}", h.finish()))
}

/// Where frame `index` of a strip is.
pub fn strip_frame_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("{index:04}.jpg"))
}

const STRIP_DONE: &str = "done";

/// Whether the strip in `dir` was written to its end.
pub fn strip_done(dir: &Path) -> bool {
    dir.join(STRIP_DONE).is_file()
}

/// Whether frame `index` of the strip in `dir` can be read: the file after it exists (so it is
/// whole) or the strip is done.
pub fn strip_frame_ready(dir: &Path, index: usize) -> bool {
    strip_frame_path(dir, index).is_file() && (strip_done(dir) || strip_frame_path(dir, index + 1).is_file())
}

/// Decode every frame of `movie` once into the cache (`STRIP_EDGE` pixels on the long side), so a
/// slider can show any frame at once. Blocks until done; frames appear in order while it runs
/// ([`strip_frame_ready`]). A strip already made is reused. Returns the folder.
pub fn make_strip(run: &FrameRunner, movie: &Path) -> Result<PathBuf, String> {
    let dir = strip_dir(movie);
    if strip_done(&dir) {
        return Ok(dir);
    }
    if let Some(parent) = dir.parent() {
        forget_old_strips(parent, &dir);
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    run(&FrameRequest { movie: movie.to_path_buf(), seconds: 0.0, out: dir.join("%04d.jpg"), strip_edge: Some(STRIP_EDGE) })?;
    std::fs::write(dir.join(STRIP_DONE), b"").map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Remove all but the newest strips in `parent`, never `keep`.
fn forget_old_strips(parent: &Path, keep: &Path) {
    let mut strips: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("strip-") && e.path() != keep)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    strips.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in strips.into_iter().skip(KEPT_STRIPS - 1) {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// A JPEG preview of the frame at `seconds`, in the cache folder and named by photo and
/// millisecond, so asking for the same moment again costs nothing.
pub fn preview_frame(run: &FrameRunner, movie: &Path, photo: u64, seconds: f64) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("lightcraft-live");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0) > MAX_CACHED_FRAMES {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let out = dir.join(format!("{photo}-{}.jpg", (seconds * 1000.0).round() as u64));
    if !out.is_file() {
        run(&FrameRequest { movie: movie.to_path_buf(), seconds, out: out.clone(), strip_edge: None })?;
    }
    Ok(out)
}

/// The runner a session uses: the one it was given, else ffmpeg when installed.
pub fn runner_for(given: Option<FrameRunner>) -> Option<FrameRunner> {
    given.or_else(ffmpeg_runner)
}

/// Why frames can't be taken, for the user.
pub const NO_FFMPEG: &str = "Taking frames out of a photo's movie needs ffmpeg, which wasn't found. Install it (on a Mac: `brew install ffmpeg`) \
     or set LIGHTCRAFT_FFMPEG to its path, then try again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_edited_still_names_the_original_movie_too() {
        let stems = movie_stems(Path::new("/p/IMG_E0042.HEIC"));
        assert_eq!(stems, vec!["img_e0042".to_string(), "img_0042".to_string()]);
        assert_eq!(movie_stems(Path::new("/p/IMG_0042.HEIC")), vec!["img_0042".to_string()]);
    }

    #[test]
    fn the_seek_comes_before_the_input_so_it_is_taken_before_decoding() {
        let args = ffmpeg_args(&FrameRequest { movie: "/m/a b.MOV".into(), seconds: 1.25, out: "/o/f.jpg".into(), strip_edge: None });
        let at = |s: &str| args.iter().position(|a| a == s).expect("present");
        assert!(at("-ss") < at("-i"));
        // a hair early, so rounding never skips past the frame asked for
        let ss: f64 = args[at("-ss") + 1].parse().expect("a number");
        assert!(ss < 1.25 && ss > 1.24, "{ss}");
        // a path with a space stays one argument, and JPEG gets a quality
        assert!(args.contains(&"/m/a b.MOV".to_string()));
        assert!(args.contains(&"-q:v".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("/o/f.jpg"));
    }
}
