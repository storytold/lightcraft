//! Measure Dehaze before and after the V30 and V58 changes (issues #1237, #2369).
//! Adapted from Matthew James Sivak's LightCraft PR #1286 (7988b8bd04).
//!
//! `cargo run --release -p lightcraft-pipeline --example dehaze_report -- [--size 1200] [--out DIR] [sRGB-image…]`
//!
//! The report compares each setting with Dehaze 0. Median and fifth-percentile luminance
//! are linear sRGB values. Halo widths and grey-patch CIE L*C*h° are measured on the
//! procedural valley, which has a fixed edge and patch. `--out` also saves PNGs and a contact
//! sheet per scene and process.
//!
//! The last table lays haze of a known strength over every generated demo scene and gives the mean ΔE*ab between the
//! dehazed render and the scene without haze. Its first row has no haze: what Dehaze costs a clear photo.

use std::error::Error;
use std::io::{Error as IoError, ErrorKind};
use std::path::{Path, PathBuf};

use craft_image_codecs::{ChannelLayout, Format, Image, SampleType};
use lightcraft_color::{REC2020, SRGB, transfer::decode_srgb8};
use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_pipeline::{RenderRequest, SourceInfo, render};
use lightcraft_raster::{Rgb32f, Rgba8, resample};
use lightcraft_scenes::haze::{black_pct, grey_lch, halo_widths, hue_diff, lay_haze, luminance_percentiles, mean_distance};
use lightcraft_scenes::{Kind, clear_valley, demo_library, hazy_valley};

/// V53 has V30's Dehaze, and otherwise renders as V58 does.
const PROCESSES: [Process; 3] = [Process::V28, Process::V53, Process::V58];
const AMOUNTS: [f64; 6] = [-100.0, -50.0, 0.0, 25.0, 50.0, 100.0];

fn main() -> Result<(), Box<dyn Error>> {
    let mut size: usize = 1200;
    let mut out = None;
    let mut paths = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--size" => {
                let value = args.next().ok_or_else(|| IoError::new(ErrorKind::InvalidInput, "--size requires a pixel count"))?;
                size = value.parse::<u32>()?.max(64) as usize;
            }
            "--out" => {
                let path = args.next().ok_or_else(|| IoError::new(ErrorKind::InvalidInput, "--out requires a directory"))?;
                out = Some(PathBuf::from(path));
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }

    if let Some(dir) = &out {
        std::fs::create_dir_all(dir)?;
    }
    let output = out.as_deref();
    report("Hazy valley", &hazy_valley(size, (size / 3) * 2), true, output)?;
    for scene in demo_library().into_iter().filter(|s| s.kind == Kind::MistyForest) {
        report(&scene.name, &scene.render_fit(size), false, output)?;
    }
    for path in paths {
        let src = load_srgb(&path, size).map_err(|e| IoError::other(format!("{}: {e}", path.display())))?;
        let label = path.file_stem().map_or_else(|| path.display().to_string(), |s| s.to_string_lossy().into_owned());
        report(&label, &src, false, output)?;
    }
    report("Flat grey", &Rgb32f::filled(120, 80, [0.18; 3]), false, output)?;
    report_recovery(size);
    Ok(())
}

/// How near raising Dehaze brings a hazy scene to the same scene without haze.
fn report_recovery(size: usize) {
    const RAISED: [f64; 5] = [0.0, 25.0, 50.0, 75.0, 100.0];
    let distances = |hazy: &Rgb32f, clear: &Rgb32f, process, below: usize| {
        let part = |img: &Rgba8| img.crop(0, below, img.width, img.height - below);
        let clear = part(&develop(clear, process, 0.0));
        RAISED.map(|a| mean_distance(&part(&develop(hazy, process, a)), &clear))
    };
    let print = |process: Process, d: [f32; 5]| println!("V{:<3}  {}", process.version().0, d.map(|d| format!("{d:>6.2}")).join(" "));
    let (hazy, clear) = (hazy_valley(size, (size / 3) * 2), clear_valley(size, (size / 3) * 2));
    println!("\nMean ΔE*ab to the scene without haze, at Dehaze 0, +25, +50, +75 and +100\nHazy valley, whole, then its ground (lower three fifths)");
    for process in PROCESSES {
        print(process, distances(&hazy, &clear, process, 0));
        print(process, distances(&hazy, &clear, process, hazy.height * 2 / 5));
    }
    let scenes: Vec<Rgb32f> = demo_library().iter().map(|s| s.render_fit(480)).collect();
    for (name, far, near) in [("No haze", 1.0, 1.0), ("Light haze", 0.75, 0.95), ("Medium haze", 0.5, 0.9), ("Heavy haze", 0.25, 0.75)] {
        println!("{name} over {} demo scenes", scenes.len());
        for process in PROCESSES {
            let all: Vec<_> = scenes.iter().map(|s| distances(&lay_haze(s, far, near), s, process, 0)).collect();
            print(process, std::array::from_fn(|i| all.iter().map(|d| d[i]).sum::<f32>() / all.len().max(1) as f32));
        }
    }
}

fn report(name: &str, src: &Rgb32f, valley: bool, out: Option<&Path>) -> Result<(), Box<dyn Error>> {
    println!("\n{name} ({} × {})", src.width, src.height);
    for process in PROCESSES {
        println!("Process V{}", process.version().0);
        let renders = AMOUNTS.map(|a| develop(src, process, a));
        let base = &renders[2];
        let [base_shadow, base_median] = luminance_percentiles(base, [5, 50]);
        let base_black = black_pct(base);
        println!("Dehaze  Median   ΔEV    Black %  Δblack pp  Shadow p5  Δshadow EV");
        println!("  Base  {base_median:>6.4}          {base_black:>7.2}             {base_shadow:>9.4}");
        for (amount, img) in AMOUNTS.into_iter().zip(&renders) {
            let [shadow, median] = luminance_percentiles(img, [5, 50]);
            let black = black_pct(img);
            println!(
                "{amount:>+6.0}  {median:>6.4}  {:>+6.2}  {black:>7.2}  {:>+9.2}  {shadow:>9.4}  {:>+10.2}",
                ev_shift(base_median, median),
                black - base_black,
                ev_shift(base_shadow, shadow),
            );
        }
        if valley {
            report_valley(&renders, base);
        }
        if let Some(dir) = out {
            save(dir, name, process, &renders)?;
        }
    }
    Ok(())
}

fn ev_shift(before: f32, after: f32) -> f32 {
    // A half-code floor keeps the report finite when a region renders black.
    let floor = decode_srgb8(1) * 0.5;
    (after.max(floor) / before.max(floor)).log2()
}

fn report_valley(renders: &[Rgba8; AMOUNTS.len()], base: &Rgba8) {
    let [_, _, base_hue] = grey_lch(base);
    println!("Dehaze  Halo dark px  Halo bright px   Grey L*    C*     h°     Δh°");
    for (amount, img) in AMOUNTS.into_iter().zip(renders) {
        let (dark, bright) = halo_widths(img);
        let [light, chroma, hue] = grey_lch(img);
        let drift = hue_diff(hue, base_hue);
        println!("{amount:>+6.0}  {dark:>12.1}  {bright:>14.1}  {light:>8.2}  {chroma:>5.2}  {hue:>5.1}  {drift:>+6.1}");
    }
}

fn develop(src: &Rgb32f, process: Process, amount: f64) -> Rgba8 {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
    s.effects.dehaze = amount;
    render(src, &SourceInfo::default(), &s, &RenderRequest::fit(src.width, src.height)).image
}

fn load_srgb(path: &Path, size: usize) -> Result<Rgb32f, Box<dyn Error>> {
    let raw = std::fs::read(path)?;
    let img = craft_image_codecs::decode(&raw)?.convert(ChannelLayout::Rgb, SampleType::U8);
    let to_2020 = SRGB.to_space(&REC2020);
    let (width, height) = (img.width() as usize, img.height() as usize);
    let data = img.data().as_chunks::<3>().0.iter().map(|c| to_2020.apply_f32(c.map(decode_srgb8))).collect();
    Ok(resample::fit(&Rgb32f { width, height, data }, size, size, resample::Filter::Box))
}

fn save(dir: &Path, name: &str, process: Process, renders: &[Rgba8; AMOUNTS.len()]) -> Result<(), Box<dyn Error>> {
    let stem: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let stem = format!("{}-v{}", stem.trim_matches('-'), process.version().0);
    for (amount, img) in AMOUNTS.into_iter().zip(renders) {
        write_png(&dir.join(format!("{stem}-{amount:+.0}.png")), img)?;
    }
    let (w, h) = ((renders[0].width / 2).max(1), (renders[0].height / 2).max(1));
    let sheet = Rgba8::from_fn(3 * w, 2 * h, |x, y| renders[y / h * 3 + x / w].get(2 * (x % w), 2 * (y % h)));
    write_png(&dir.join(format!("{stem}-sheet.png")), &sheet)
}

fn write_png(path: &Path, img: &Rgba8) -> Result<(), Box<dyn Error>> {
    let pixels = img.data.iter().copied().flatten().collect();
    let image = Image::from_u8(img.width.try_into()?, img.height.try_into()?, ChannelLayout::Rgba, pixels)?;
    let png = craft_image_codecs::encode(&image, Format::Png, &Default::default())?;
    std::fs::write(path, png)?;
    Ok(())
}
