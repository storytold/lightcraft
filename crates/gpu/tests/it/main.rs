//! The integration tests, one module per file, linked into one test binary.
//! Binaries of their own: `tests/shutdown.rs` and `tests/shutdown_first.rs` close the GPU for the whole
//! process, `tests/memory.rs` checks the process's device-memory counters, which renders on other test
//! threads would change, and `tests/display.rs` and `tests/window_pending.rs` adopt (or wait for) the
//! window's device, once per process. `tests/fallback.rs` observes the process-wide fallback reason.

mod equivalence;
#[cfg(not(target_arch = "wasm32"))]
mod gpu_probe;
#[cfg(feature = "sam")]
mod sam3_backbone;
#[cfg(feature = "sam")]
mod sam3_detr;
#[cfg(feature = "sam")]
mod sam3_mask_decoder;
#[cfg(feature = "sam")]
mod sam3_necks;
mod thumbs_bench;
