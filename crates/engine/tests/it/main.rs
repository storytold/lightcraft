//! The integration tests, one module per file, linked into one test binary.

#[cfg(feature = "denoise")]
mod denoise_cpu;
#[cfg(feature = "denoise")]
mod denoise_real;
mod library_sync;
mod orf_withdrawal;
mod peer_sync;
mod preview_read;
