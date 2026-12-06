use super::*;

/// The kernels validate without a GPU.
#[test]
fn the_kernels_validate_without_a_gpu() {
    for k in [Kernel::Dw, Kernel::Gather, Kernel::Grouped, Kernel::Add, Kernel::S2d] {
        assert_eq!(crate::validate_wgsl(&format!("{k:?}"), source(k)), Ok(()), "{k:?}");
    }
}

fn picture(len: usize, seed: u64) -> Vec<f32> {
    let mut s = seed | 1;
    (0..len)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            (s.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32 / (1u64 << 24) as f32
        })
        .collect()
}

/// The network on the card, or `None` (with a note) on a machine with no usable GPU.
fn gpu(net: &Net, tile: usize) -> Option<NlmfGpu> {
    let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match NlmfGpu::new(net, tile) {
        Ok(g) => Some(g),
        Err(why) => {
            lightcraft_testkit::skip!(Gpu, "{why}");
            None
        }
    }
}

/// Largest difference between the card's and the processor's answers, relative to the largest value.
fn apart(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    assert!(a.iter().chain(b).all(|v| v.is_finite()), "a result that is not a number is never close");
    let scale = b.iter().fold(1e-6f32, |m, v| m.max(v.abs()));
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max) / scale
}

#[test]
fn the_card_gives_what_the_processor_gives() {
    let net = Net::from_state_dict(&lightcraft_denoise::nlmf::synthetic_weights(8)).unwrap();
    let t = 32;
    let Some(card) = gpu(&net, t) else { return };
    let x = picture(8 * t * t, 3);
    let want = Forward::forward(&net, &x, t).unwrap();
    let got = card.forward(&x, t).unwrap();
    assert!(apart(&got, &want) < 1e-3, "card and processor differ by {}", apart(&got, &want));
    // a second tile on the same workspaces, and a tile of the wrong size
    let x2 = picture(8 * t * t, 9);
    assert!(apart(&card.forward(&x2, t).unwrap(), &Forward::forward(&net, &x2, t).unwrap()) < 1e-3);
    assert!(card.forward(&x2, 16).is_err());
}

/// Opt-in: the published weights on a 128-cell tile, card against processor, and the card's time.
/// `LC_NLMF_CKPT=<rawnoise_25_15_9nbr.ckpt> cargo test -p lightcraft-gpu --features denoise --release --lib nlmf -- --ignored --nocapture`
#[test]
#[ignore = "needs the published weights: set LC_NLMF_CKPT"]
fn the_published_model_on_the_card() {
    let Some(path) = std::env::var_os("LC_NLMF_CKPT") else { return };
    let net = Net::from_state_dict(&lightcraft_denoise::torch::read_state_dict(std::path::Path::new(&path)).unwrap()).unwrap();
    let t = 128;
    let Some(card) = gpu(&net, t) else { return };
    eprintln!("{} · {} MB a tile", card.adapter(), card.bytes_per_tile() >> 20);
    let mut x = picture(8 * t * t, 5);
    for px in x.as_chunks_mut::<8>().0 {
        for i in 0..4 {
            px[i] = 0.2 + 0.1 * px[i];
            px[4 + i] = (0.004 * px[i] + 0.00002f32).sqrt();
        }
    }
    let want = Forward::forward(&net, &x, t).unwrap();
    let _ = card.forward(&x, t).unwrap();
    let started = std::time::Instant::now();
    let got = card.forward(&x, t).unwrap();
    eprintln!("card: {:.0} ms a 128-cell tile; apart {:.2e}", started.elapsed().as_secs_f64() * 1000.0, apart(&got, &want));
    assert!(apart(&got, &want) < 1e-3);
}
