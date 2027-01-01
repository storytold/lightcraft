//! Run the model on a raw network input, for a numeric comparison with the reference
//! implementation, or on a photo, to look at what it sees.
//!
//! `cargo run --release -p lightcraft-depth --example depth_dump -- <model dir> <input.f32> <width> <height> <out.f32>`:
//! `input.f32` is `3 × height × width` little-endian `f32` (red, green, blue planes, already
//! normalized), both sides multiples of 14; `out.f32` gets the `height × width` inverse depth,
//! row-major.
//!
//! `cargo run --release -p lightcraft-depth --example depth_dump -- <model dir> <photo> <out.png>`:
//! a greyscale picture of the inverse depth (near = bright). EXIF orientation is not applied, and
//! the photo's longest edge may be at most [`lightcraft_depth::MAX_INPUT_EDGE`].

use std::ffi::OsString;
use std::path::Path;

use lightcraft_depth::DepthModel;

const USAGE: &str = "usage: depth_dump <model dir> <input.f32> <width> <height> <out.f32> | <model dir> <photo> <out.png>";

type Run = Result<(), Box<dyn std::error::Error>>;

fn main() -> Run {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [dir, input, width, height, out] => {
            let number = |a: &OsString| -> Result<usize, Box<dyn std::error::Error>> { Ok(a.to_str().ok_or(USAGE)?.parse()?) };
            raw(Path::new(dir), Path::new(input), number(width)?, number(height)?, Path::new(out))
        }
        [dir, photo, out] => picture(Path::new(dir), Path::new(photo), Path::new(out)),
        _ => Err(USAGE.into()),
    }
}

fn raw(dir: &Path, input: &Path, width: usize, height: usize, out: &Path) -> Run {
    let bytes = std::fs::read(input)?;
    let (samples, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err("input is not a whole number of little-endian f32 samples".into());
    }
    let planes = samples.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let depth = DepthModel::load(dir)?.infer_planar(planes, width, height)?;
    std::fs::write(out, depth.disparity.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())?;
    Ok(())
}

fn picture(dir: &Path, photo: &Path, out: &Path) -> Run {
    let img = lightcraft_codecs::decode(&std::fs::read(photo)?, lightcraft_codecs::DecodeOptions::default())?.to_srgb8();
    let rgb: Vec<[f32; 3]> = img.data.iter().map(|&[r, g, b, _]| [r, g, b].map(|c| f32::from(c) / 255.0)).collect();
    let model = DepthModel::load(dir)?;
    let t = std::time::Instant::now();
    let depth = model.infer(&rgb, img.width, img.height)?;
    eprintln!("{}×{} analyzed in {:.1?}", depth.width, depth.height, t.elapsed());
    let near = depth.disparity.iter().copied().fold(f32::MIN_POSITIVE, f32::max);
    let grey: Vec<u8> = depth.disparity.iter().map(|d| (d / near * 255.0).clamp(0.0, 255.0) as u8).collect();
    let (w, h) = (u32::try_from(depth.width)?, u32::try_from(depth.height)?);
    let image = lightcraft_codecs::EncodeImage::new(w, h, 1, lightcraft_codecs::Samples::U8(&grey));
    std::fs::write(out, lightcraft_codecs::encode_png(&image, &lightcraft_codecs::EncodeMeta::default())?)?;
    Ok(())
}
