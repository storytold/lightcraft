//! Bench of the built-in X-Trans denoiser: noise added to the mosaic of clean X-Trans raws, cleaned again and scored.
//! `xtrans_denoise_bench [key=value…] -- FILE…` (keys of `Params`, or `sweep`), or `noise -- FILE…` to print each file's noise.
use lightcraft_denoise_core::xtrans::{Params, Pattern, denoise, measure_noise};
use lightcraft_raw::{RawData, RawImage};

fn mosaic(raw: &RawImage, side: usize) -> (Vec<f32>, usize, usize, Pattern) {
    let RawData::U16(d) = &raw.data else { panic!("not integer data") };
    let a = raw.active_area;
    let (w, h) = (side.min(a.width) / 6 * 6, side.min(a.height) / 6 * 6);
    let (x0, y0) = (a.x + (a.width - w) / 2, a.y + (a.height - h) / 2);
    let cfa = raw.cfa.as_ref().unwrap();
    let pattern = std::array::from_fn(|y| std::array::from_fn(|x| cfa.color_at(x0 + x, y0 + y)));
    let (black, white) = (raw.black.mean(), raw.white[0]);
    let m = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| (f32::from(d[(y0 + y) * raw.width + x0 + x]) - black) / (white - black))
        .collect();
    (m, w, h, pattern)
}

/// PSNR per photosite, and of the per-colour means over 12 × 12 areas (blotches), both on a square-root scale.
fn score(a: &[f32], b: &[f32], w: usize, p: &Pattern) -> (f64, f64) {
    let f = |v: f32| f64::from(v.max(0.0).sqrt());
    let e = a.iter().zip(b).map(|(x, y)| (f(*x) - f(*y)).powi(2)).sum::<f64>() / a.len() as f64;
    let (cw, ch) = (w / 12, a.len() / w / 12);
    let (mut s, mut k) = (vec![0f64; cw * ch * 3], vec![0f64; cw * ch * 3]);
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let (px, py) = (i % w, i / w);
        if px / 12 < cw && py / 12 < ch {
            let c = (py / 12 * cw + px / 12) * 3 + p[py % 6][px % 6] as usize;
            s[c] += f(*x) - f(*y);
            k[c] += 1.0;
        }
    }
    let low = s.iter().zip(&k).map(|(s, k)| (s / k).powi(2)).sum::<f64>() / s.len() as f64;
    (-10.0 * e.log10(), -10.0 * low.log10())
}

/// Colour detail: R-G and B-G of 6 x 6 cells less their mean over 7 x 7 cells. PSNR of it, and the share of the true
/// picture's that is kept (the slope of the cleaned against the true one).
fn colour(a: &[f32], b: &[f32], w: usize, p: &Pattern) -> (f64, f64) {
    let (cw, ch) = (w / 6, a.len() / w / 6);
    let detail = |m: &[f32]| -> Vec<f64> {
        let (mut s, mut k) = (vec![0f64; cw * ch * 3], vec![0f64; cw * ch * 3]);
        for (i, x) in m.iter().enumerate() {
            let c = (i / w / 6 * cw + i % w / 6) * 3 + p[i / w % 6][i % w % 6] as usize;
            s[c] += f64::from(x.max(0.0).sqrt());
            k[c] += 1.0;
        }
        let v: Vec<f64> = s.iter().zip(&k).map(|(s, k)| s / k).collect();
        let mut out = vec![];
        for y in 3..ch - 3 {
            for x in 3..cw - 3 {
                for c in [0, 2] {
                    let d = |x: usize, y: usize| v[(y * cw + x) * 3 + c] - v[(y * cw + x) * 3 + 1];
                    let mean = (0..49).map(|i| d(x + i % 7 - 3, y + i / 7 - 3)).sum::<f64>() / 49.0;
                    out.push(d(x, y) - mean);
                }
            }
        }
        out
    };
    let (x, y) = (detail(a), detail(b));
    let e = x.iter().zip(&y).map(|(x, y)| (x - y).powi(2)).sum::<f64>() / x.len() as f64;
    (-10.0 * e.log10(), x.iter().zip(&y).map(|(x, y)| x * y).sum::<f64>() / x.iter().map(|x| x * x).sum::<f64>())
}

fn main() -> Result<(), lightcraft_denoise_core::run::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // (cargo takes the first `--` for itself: without one here, everything is a file)
    let split = args.iter().position(|a| a == "--");
    let cut = split.unwrap_or(0);
    let files = &args[split.map_or(0, |i| i + 1)..];
    let raws: Vec<_> = files
        .iter()
        .map(|f| (f.rsplit(['/', '\\']).next().unwrap().to_string(), lightcraft_raw::decode(&std::fs::read(f).unwrap()).unwrap()))
        .collect();
    if args[..cut].iter().any(|a| a == "noise") {
        for (n, r) in &raws {
            let (m, w, h, p) = mosaic(r, 100_000);
            let e = measure_noise(&m, w, h, &p).unwrap();
            println!("{n} a={:.3e} b={:.3e} sd at 0.18: {:.4}", e.0, e.1, (e.0 * 0.18 + e.1).sqrt());
        }
        return Ok(());
    }
    let mut noise = (4.0e-3f32, 1.0e-5f32);
    let mut base = Params::default();
    let mut sets = vec![];
    let apply = |p: &mut Params, k: &str, v: f32| match k {
        "block" => p.block = v as usize,
        "search" => p.search = v as usize,
        "group" => p.group = v as usize,
        "tau1" => p.tau1 = v,
        "tau2" => p.tau2 = v,
        "lambda" => p.lambda = v,
        "sigma" => p.sigma = v,
        "level" => p.level = v as usize,
        "common" => p.common = v,
        "restore" => p.restore = v as usize,
        "chance" => p.chance = v,
        "like" => p.like = v,
        _ => panic!("{k}"),
    };
    // `k=v` sets the base; `k=v1,v2,…` tries each value on it
    for a in &args[..cut] {
        let (k, v) = a.split_once('=').unwrap();
        let vs: Vec<f32> = v.split(',').map(|v| v.parse().unwrap()).collect();
        match (k, vs.as_slice()) {
            ("a", [v]) => noise.0 = *v,
            ("b", [v]) => noise.1 = *v,
            (k, [v]) => apply(&mut base, k, *v),
            (k, vs) => sets.extend(vs.iter().map(|v| (k.to_string(), *v))),
        }
    }
    sets.insert(0, (String::new(), 0.0));
    let data: Vec<_> = raws
        .iter()
        .map(|(_, r)| {
            let (m, w, h, p) = mosaic(r, 1536);
            let mut s = 0x9e37_79b9_7f4a_7c15u64;
            let mut u = move || {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                ((s >> 40) as f32 + 0.5) / (1u64 << 24) as f32
            };
            let noisy: Vec<f32> = m
                .iter()
                .map(|&v| {
                    let g = (-2.0 * u().ln()).sqrt() * (std::f32::consts::TAU * u()).cos();
                    (v + g * (noise.0 * v.max(0.0) + noise.1).sqrt()).min(1.0)
                })
                .collect();
            let est = measure_noise(&noisy, w, h, &p).unwrap_or(noise);
            let s0 = score(&m, &noisy, w, &p);
            (m, noisy, w, h, p, est, s0)
        })
        .collect();
    for ((n, _), d) in raws.iter().zip(&data) {
        println!("{n}: noisy {:.2} / {:.2}; measured a={:.2e} b={:.2e}", d.6.0, d.6.1, d.5.0, d.5.1);
    }
    for (k, v) in sets {
        let mut p = base;
        if !k.is_empty() {
            apply(&mut p, &k, v);
        }
        let t = std::time::Instant::now();
        let mut line = String::new();
        let (mut x, mut y, mut cx, mut cy) = (0.0, 0.0, 0.0, 0.0);
        for (m, noisy, w, h, pat, est, _) in &data {
            let out = denoise(noisy, *w, *h, pat, *est, &p, &Default::default())?;
            let s = score(m, &out, *w, pat);
            let c = colour(m, &out, *w, pat);
            line += &format!(" {:.1}/{:.0}%", c.0, c.1 * 100.0);
            cx += c.0 / data.len() as f64;
            cy += c.1 / data.len() as f64;
            x += s.0 / data.len() as f64;
            y += s.1 / data.len() as f64;
        }
        println!(
            "{:14} fine {x:.2} blotch {y:.2} colour {cx:.2} kept {:.0}%  {:.1}s |{line}",
            if k.is_empty() { "base".into() } else { format!("{k}={v}") },
            cy * 100.0,
            t.elapsed().as_secs_f64()
        );
    }
    Ok(())
}
