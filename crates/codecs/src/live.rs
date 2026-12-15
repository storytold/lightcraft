//! Live Photo companion movies: the QuickTime `.MOV` an iPhone writes next to its still.
//! Reads from the movie's headers alone (no frame is decoded): the content identifier that
//! pairs it with the still, duration, frame rate, and the key photo's moment, which the phone
//! records as the start of the one sample on the `still-image-time` timed-metadata track.
//! Scope: facts for pairing and a key-frame picker; frame decoding lives in the engine.

use craft_media::ByteSource;
use craft_media::isobmff::{CodecConfig, Mp4File, Track, TrackKind, open};

const CONTENT_ID_KEY: &str = "com.apple.quicktime.content.identifier";
const STILL_TIME_KEY: &[u8] = b"com.apple.quicktime.still-image-time";

/// What a Live Photo's movie says about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveVideo {
    /// The UUID shared with the still image, when the movie names one.
    pub content_id: Option<String>,
    /// Length in seconds.
    pub duration: f64,
    /// The key photo's moment in seconds from the start, when the movie records one.
    pub still_time: Option<f64>,
    /// Picture size of the video track, before any rotation it asks for.
    pub width: u32,
    pub height: u32,
    /// Frames per second of the video track.
    pub frame_rate: Option<f64>,
    /// Number of frames that are shown.
    pub frames: u32,
    /// When each video frame is shown, in seconds, in the order they are shown.
    pub frame_times: Vec<f64>,
}

/// Read a movie file's Live Photo facts; `None` when it isn't a readable QuickTime / MP4 movie
/// with a video track.
pub fn read_live_video<S: ByteSource>(src: S) -> Option<LiveVideo> {
    let file = open(src).ok()?;
    describe(&file)
}

fn describe(file: &Mp4File) -> Option<LiveVideo> {
    let video = file.tracks.iter().find(|t| t.kind == TrackKind::Video)?;
    let movie_seconds = if file.timescale > 0 { file.duration as f64 / f64::from(file.timescale) } else { 0.0 };
    let track_seconds = seconds(video, i64::try_from(video.duration).ok()?).unwrap_or(0.0);
    let duration = if movie_seconds > 0.0 { movie_seconds } else { track_seconds };
    // The frames that are shown: samples that start at or after the movie's end (a trailing one the
    // edit list cuts off) are never displayed, and decoders do not output them.
    let mut frame_times: Vec<f64> =
        (0..video.samples.len()).filter_map(|i| seconds(video, video.presentation_pts(i)?)).filter(|t| t.is_finite()).collect();
    frame_times.sort_by(f64::total_cmp);
    frame_times.retain(|t| *t < duration - 1e-6);
    let frames = u32::try_from(frame_times.len()).unwrap_or(u32::MAX);
    let frame_rate = (track_seconds > 0.0 && frames > 1).then(|| f64::from(frames) / track_seconds);
    Some(LiveVideo {
        content_id: file.metadata.get(CONTENT_ID_KEY).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        duration,
        still_time: still_time(file),
        width: video.width,
        height: video.height,
        frame_rate,
        frames,
        frame_times,
    })
}

fn seconds(track: &Track, ticks: i64) -> Option<f64> {
    (track.timescale > 0).then(|| ticks as f64 / f64::from(track.timescale))
}

/// The start of the first sample on the track whose sample description names the still-image-time key.
fn still_time(file: &Mp4File) -> Option<f64> {
    let track = file.tracks.iter().find(|t| {
        t.entries
            .iter()
            .any(|e| matches!(&e.codec, CodecConfig::Unknown { raw, .. } if raw.windows(STILL_TIME_KEY.len()).any(|w| w == STILL_TIME_KEY)))
    })?;
    let t = seconds(track, track.presentation_pts(0)?)?;
    (t.is_finite() && t >= 0.0).then_some(t)
}

/// Synthetic Live Photo movies for tests (here and in the engine): headers only, no real frames.
#[cfg(any(test, feature = "testdata"))]
pub mod testdata {
    use super::{CONTENT_ID_KEY, STILL_TIME_KEY};

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut p = vec![0, 0, 0, 0];
        p.extend_from_slice(body);
        boxed(kind, &p)
    }

    fn be32(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// A track of `samples` 20-tick samples at timescale 600, presented `lead_in` ticks late (an
    /// empty edit before the media, which is how a writer places a sample that starts after zero).
    fn track(id: u32, handler: &[u8; 4], entry: Vec<u8>, samples: u32, lead_in: u32) -> Vec<u8> {
        let mut tkhd = be32(&[0, 0, id, 0, 0]);
        tkhd.extend(vec![0; 52]);
        tkhd.extend(be32(&[1440 << 16, 1080 << 16]));
        let mdhd = full(b"mdhd", &be32(&[0, 0, 600, samples * 20, 0x55C4_0000]));
        let mut hdlr_body = be32(&[0]);
        hdlr_body.extend_from_slice(handler);
        hdlr_body.extend(vec![0; 13]);
        let stsd = full(b"stsd", &[be32(&[1]), entry].concat());
        let stts = full(b"stts", &be32(&[1, samples, 20]));
        let stsc = full(b"stsc", &be32(&[1, 1, samples, 1]));
        let stsz = full(b"stsz", &be32(&[1, samples]));
        let stco = full(b"stco", &be32(&[1, 0]));
        let minf = boxed(b"minf", &boxed(b"stbl", &[stsd, stts, stsc, stsz, stco].concat()));
        let mdia = boxed(b"mdia", &[mdhd, full(b"hdlr", &hdlr_body), minf].concat());
        let mut parts = vec![full(b"tkhd", &tkhd)];
        if lead_in > 0 {
            let elst = full(b"elst", &be32(&[2, lead_in, u32::MAX, 0x0001_0000, samples * 20, 0, 0x0001_0000]));
            parts.push(boxed(b"edts", &elst));
        }
        parts.push(mdia);
        boxed(b"trak", &parts.concat())
    }

    pub fn synthetic_movie(content_id: &str, still_at: Option<u32>) -> Vec<u8> {
        let mut mvhd = be32(&[0, 0, 600, 1800, 0x0001_0000, 0x0100_0000]);
        mvhd.extend(vec![0; 70]);
        let sample_entry = |kind: &[u8; 4], inner: Vec<u8>| {
            let mut e = vec![0; 6];
            e.extend_from_slice(&[0, 1]);
            e.extend(inner);
            boxed(kind, &e)
        };
        let video_entry = sample_entry(b"avc1", vec![0; 70]);
        let mebx = sample_entry(b"mebx", boxed(b"keys", &boxed(b"mdta", STILL_TIME_KEY)));
        let keys = full(b"keys", &[be32(&[1]), boxed(b"mdta", CONTENT_ID_KEY.as_bytes())].concat());
        let mut data = be32(&[1, 0]);
        data.extend_from_slice(content_id.as_bytes());
        let ilst = boxed(b"ilst", &boxed(&1u32.to_be_bytes(), &boxed(b"data", &data)));
        let mut hdlr_body = be32(&[0]);
        hdlr_body.extend_from_slice(b"mdta");
        hdlr_body.extend(vec![0; 13]);
        let meta = boxed(b"meta", &[full(b"hdlr", &hdlr_body), keys, ilst].concat());
        let mut moov = vec![full(b"mvhd", &mvhd), meta, track(1, b"vide", video_entry, 90, 0)];
        if let Some(ticks) = still_at {
            moov.push(track(2, b"meta", mebx, 1, ticks));
        }
        [boxed(b"ftyp", b"qt  \0\0\0\0qt  "), boxed(b"moov", &moov.concat())].concat()
    }

    /// A movie of 90 frames over 3 s naming `content_id`; with `still_at` (ticks of 1/600 s) it also
    /// has the timed track that marks the key photo.
    pub fn movie(content_id: &str, still_at: Option<u32>) -> Vec<u8> {
        synthetic_movie(content_id, still_at)
    }
}

#[cfg(test)]
mod tests {
    use super::testdata::movie;
    use super::*;

    #[test]
    fn reads_the_identifier_duration_and_key_frame_time() {
        let live = read_live_video(movie("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47", Some(300))).expect("readable");
        assert_eq!(live.content_id.as_deref(), Some("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47"));
        assert!((live.duration - 3.0).abs() < 1e-6);
        assert_eq!(live.frames, 90);
        // one time per frame, in order, from the start
        assert_eq!(live.frame_times.len(), 90);
        assert!(live.frame_times.windows(2).all(|w| w[0] < w[1]));
        assert!(live.frame_times[0].abs() < 1e-9);
        assert!(live.frame_rate.is_some_and(|f| f > 25.0));
        // The sample is presented after a 300-tick (0.5 s) empty edit.
        assert!(live.still_time.is_some_and(|t| (t - 0.5).abs() < 1e-6), "{:?}", live.still_time);
    }

    #[test]
    fn a_movie_without_the_timed_track_has_no_key_frame_time() {
        let live = read_live_video(movie("ABC", None)).expect("readable");
        assert_eq!(live.still_time, None);
    }

    #[test]
    fn anything_that_is_not_a_movie_reads_as_none() {
        assert_eq!(read_live_video(b"not a movie at all".to_vec()), None);
        assert_eq!(read_live_video(Vec::new()), None);
    }
}
