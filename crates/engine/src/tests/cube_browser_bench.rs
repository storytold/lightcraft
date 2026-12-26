//! The profile browser's cost with many imported `.cube` profiles (issue #1001): building one variant
//! job per profile (each takes a snapshot of the imported profiles and salts its key with the
//! profile's fingerprint). Run in release:
//! `cargo test --release -p lightcraft-engine --lib -- --ignored --exact tests::cube_browser_bench::bench_profile_browser_jobs_with_220_cubes --nocapture`

use serde_json::json;

use crate::Session;

fn cube17(seed: usize) -> String {
    let n = 17;
    let mut t = format!("TITLE \"Bench {seed}\"\nLUT_3D_SIZE {n}\n");
    let k = 0.5 + (seed % 97) as f32 / 97.0;
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let f = |v: usize| v as f32 / (n - 1) as f32;
                t.push_str(&format!("{:.6} {:.6} {:.6}\n", (f(r) * k).min(1.0), f(g), f(b) * (1.5 - k).clamp(0.0, 1.0)));
            }
        }
    }
    t
}

#[test]
#[ignore]
fn bench_profile_browser_jobs_with_220_cubes() {
    let dir = std::env::temp_dir().join(format!("lc-cube-bench-{}", std::process::id()));
    let pack = dir.join("Bench Pack");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&pack).unwrap();
    for i in 0..220 {
        std::fs::write(pack.join(format!("b{i:03}.cube")), cube17(i)).unwrap();
    }
    let mut s = Session::with_demo();
    let r = s.execute("profile.import", &json!({"paths": [pack.to_string_lossy()]})).unwrap();
    let ids: Vec<String> = r["imported"].as_array().unwrap().iter().map(|v| v["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids.len(), 220, "{}", r["failed"]);
    let photo = s.catalog.photos().next().unwrap().id;
    let base = s.catalog.photo(photo).unwrap().develop.clone();
    let settings: Vec<_> = ids
        .iter()
        .map(|id| {
            let mut d = (*base).clone();
            d.profile.id = id.clone();
            d.profile.amount = 100.0;
            d
        })
        .collect();
    // warm up (sources, caches)
    for d in &settings {
        std::hint::black_box(s.variant_job(photo, d, 96).unwrap());
    }
    let reps: usize = std::env::var("BENCH_REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(31);
    let mut ms = Vec::new();
    for _ in 0..reps {
        let t = std::time::Instant::now();
        for d in &settings {
            std::hint::black_box(s.variant_job(photo, d, 96).unwrap());
        }
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    ms.sort_by(f64::total_cmp);
    let med = ms[ms.len() / 2];
    let (p10, p90) = (ms[ms.len() / 10], ms[ms.len() * 9 / 10]);
    eprintln!("BENCH 220 variant jobs: N={reps} median {med:.3} ms  p10 {p10:.3}  p90 {p90:.3}  min {:.3} max {:.3}", ms[0], ms[ms.len() - 1]);
    let _ = std::fs::remove_dir_all(&dir);
}
