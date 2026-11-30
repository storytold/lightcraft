//! The nonlocal matching-and-filtering raw denoiser (`lightcraft_denoise::nlmf`) as a denoise [`Model`]: its weights
//! come from the authors' PyTorch checkpoint, and it is told each photo's noise. It runs on the graphics card
//! (`lightcraft_gpu::nlmf`) when there is one and the card gives the processor's answer on a check tile, else on the
//! processor; a tile the card fails is run on the processor, so a photo is always finished.

use std::sync::atomic::{AtomicUsize, Ordering};

use lightcraft_denoise::nlmf::{Forward, Net, NlmfRunner, self_check};
use lightcraft_denoise::run::Error as RunError;
use lightcraft_gpu::nlmf::NlmfGpu;

use super::model::{Model, RunOn};
use super::{Arc, OnceLock, Path, TileRunner, Value, json};

/// Working memory of one 128-cell tile on the processor: the largest block keeps about four tensors of 25 × 32 channels.
const BYTES_PER_TILE: usize = 400 << 20;
/// Main memory of one tile run on the card.
const CARD_BYTES_PER_TILE: usize = 16 << 20;
/// Tiles at once on the processor: one, which already uses every core for its matrix products (two at once were
/// slower: they compete for the caches).
const CPU_AT_ONCE: usize = 1;
/// Tiles at once on the card: two, so one is packed and demosaiced while the other runs.
const CARD_AT_ONCE: usize = 2;
/// Largest difference (relative to the largest value) between the card's and the processor's check tile.
const AGREE: f32 = 1e-3;

/// The card, falling back to the processor for a tile the card fails.
struct CardFirst {
    card: Arc<NlmfGpu>,
    cpu: Arc<Net>,
    fell_back: Arc<AtomicUsize>,
}

impl Forward for CardFirst {
    fn forward(&self, x: &[f32], t: usize) -> Result<Vec<f32>, RunError> {
        match self.card.forward(x, t) {
            Ok(y) if y.iter().all(|v| v.is_finite()) => Ok(y),
            _ => {
                self.fell_back.fetch_add(1, Ordering::Relaxed);
                Forward::forward(self.cpu.as_ref(), x, t)
            }
        }
    }
}

/// The card set up for the model, with its check.
struct Card {
    gpu: Arc<NlmfGpu>,
    adapter: String,
    /// The check tile on the card and on the processor (ms).
    card_ms: f64,
    cpu_ms: f64,
}

pub(super) struct NlmfModel {
    cpu: Arc<Net>,
    tile: usize,
    /// For a photo that could not be measured: each tile measures its own noise, on the processor.
    fallback: NlmfRunner,
    card: OnceLock<Result<Card, String>>,
    fell_back: Arc<AtomicUsize>,
}

impl NlmfModel {
    pub(super) fn load(path: &Path, tile: usize) -> Result<NlmfModel, String> {
        let sd = lightcraft_denoise::torch::read_state_dict(path).map_err(|e| e.to_string())?;
        let net = Arc::new(Net::from_state_dict(&sd).map_err(|e| e.to_string())?);
        Ok(NlmfModel {
            fallback: NlmfRunner { net: net.clone(), noise: None },
            cpu: net,
            tile,
            card: OnceLock::new(),
            fell_back: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// Set the card up and check it against the processor on a tile of photo-like data, once.
    fn set_up_card(&self) -> Result<Card, String> {
        let gpu = Arc::new(NlmfGpu::new(&self.cpu, self.tile)?);
        let t = self.tile;
        let mut x = vec![0f32; 8 * t * t];
        for (p, px) in x.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let (y, xx) = ((p / t) as f32, (p % t) as f32);
            for i in 0..4 {
                let v = 0.2 + 0.15 * ((xx / 7.0 + i as f32).sin() * (y / 11.0).cos());
                px[i] = v;
                px[4 + i] = (0.004 * v + 0.00002f32).sqrt();
            }
        }
        let started = web_time::Instant::now();
        let want = Forward::forward(self.cpu.as_ref(), &x, t).map_err(|e| e.to_string())?;
        let cpu_ms = started.elapsed().as_secs_f64() * 1000.0;
        let _ = gpu.forward(&x, t);
        let started = web_time::Instant::now();
        let got = gpu.forward(&x, t).map_err(|e| e.to_string())?;
        let card_ms = started.elapsed().as_secs_f64() * 1000.0;
        let scale = want.iter().fold(1e-6f32, |m, v| m.max(v.abs()));
        let apart = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max) / scale;
        if got.len() != want.len() || apart.is_nan() || apart >= AGREE {
            return Err(format!("{} gave another answer than the processor on the check tile (apart {apart:.1e})", gpu.adapter()));
        }
        if card_ms >= cpu_ms {
            return Err(format!("{} is slower than the processor here ({card_ms:.0} ms against {cpu_ms:.0} ms a tile)", gpu.adapter()));
        }
        Ok(Card { adapter: gpu.adapter(), gpu, card_ms, cpu_ms })
    }

    /// The card when it may be used (setting it up the first time), else why not.
    fn card(&self, run_on: RunOn, start: bool) -> Result<&Card, String> {
        if run_on == RunOn::Cpu {
            return Err("the processor was chosen".into());
        }
        let got = if start { Some(self.card.get_or_init(|| self.set_up_card())) } else { self.card.get() };
        match got {
            None => Err("not set up yet".into()),
            Some(Err(why)) => Err(why.clone()),
            Some(Ok(_)) if lightcraft_gpu::nn::broken_reason().is_some() => {
                Err(format!("stopped after a GPU failure: {}", lightcraft_gpu::nn::broken_reason().unwrap_or_default()))
            }
            Some(Ok(c)) => Ok(c),
        }
    }
}

impl Model for NlmfModel {
    fn runner(&self, _run_on: RunOn, _threads: usize) -> (&dyn TileRunner, usize) {
        (&self.fallback, CPU_AT_ONCE)
    }

    fn for_photo(&self, mosaic: &[f32], width: usize, height: usize, run_on: RunOn) -> Option<(Box<dyn TileRunner + '_>, usize)> {
        let noise = lightcraft_denoise::builtin::measure_noise(mosaic, width, height);
        let (net, at_once): (Arc<dyn Forward>, usize) = match self.card(run_on, true) {
            Ok(c) => (Arc::new(CardFirst { card: c.gpu.clone(), cpu: self.cpu.clone(), fell_back: self.fell_back.clone() }), CARD_AT_ONCE),
            Err(_) => (self.cpu.clone(), CPU_AT_ONCE),
        };
        Some((Box::new(NlmfRunner { net, noise }), at_once))
    }

    fn self_test(&self, run_on: RunOn) -> Result<Value, String> {
        let c = self_check(&(self.cpu.clone() as Arc<dyn Forward>)).map_err(|e| e.to_string())?;
        if !(c.rms_after.is_finite() && c.rms_after < 0.5 * c.rms_before) {
            return Err(format!(
                "the model failed its self-test: a noisy test tile came out at {:.4} from the truth, from {:.4} before",
                c.rms_after, c.rms_before
            ));
        }
        // the card is set up and checked here, so the test says where the work will run
        let _ = self.card(run_on, true);
        Ok(json!({"ok": true, "rmsBefore": c.rms_before, "rmsAfter": c.rms_after, "ms": c.ms, "parameters": self.cpu.params(),
            "device": self.device(run_on)}))
    }

    fn bytes_per_tile(&self) -> usize {
        // on the card a tile only needs its input, its answer and the demosaic in main memory
        if matches!(self.card.get(), Some(Ok(_))) { CARD_BYTES_PER_TILE } else { BYTES_PER_TILE }
    }

    fn device(&self, run_on: RunOn) -> Value {
        match self.card(run_on, false) {
            Ok(c) => json!({"kind": "gpu", "adapter": c.adapter, "cardMs": c.card_ms, "cpuMs": c.cpu_ms,
                "fellBack": self.fell_back.load(Ordering::Relaxed)}),
            Err(_) if run_on != RunOn::Cpu && self.card.get().is_none() => json!({"kind": "pending"}),
            Err(why) => json!({"kind": "cpu", "retry": false, "reason": why}),
        }
    }
}
