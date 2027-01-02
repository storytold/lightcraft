//! `lightcraft-cli`: process wiring only. Everything the CLI does is in the library's `run`.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::process::ExitCode;

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

fn main() -> ExitCode {
    // `--features dhat-heap`: count allocations; the profile is written when `_heap` drops
    // (LIGHTCRAFT_DHAT_FILE, default dhat-heap.json).
    #[cfg(feature = "dhat-heap")]
    let _heap = {
        let file = std::env::var("LIGHTCRAFT_DHAT_FILE").unwrap_or_else(|_| "dhat-heap.json".into());
        lightcraft_engine::memory::set_heap_stats(|| {
            let s = dhat::HeapStats::get();
            lightcraft_engine::memory::HeapUsage { current: s.curr_bytes as u64, peak: s.max_bytes as u64 }
        });
        dhat::Profiler::builder().file_name(file).build()
    };
    lightcraft_cli::alloc_release::install();
    // Warnings (a GPU render redone on the CPU, an unknown backend name) on stderr; LIGHTCRAFT_LOG
    // or RUST_LOG picks another level (#168).
    lightcraft_engine::logging::install("lightcraft-cli");
    // `std::io::stdout()`, not its lock: a writer thread (MCP) writes to the same stream.
    let code = lightcraft_cli::run(std::env::args_os(), &mut std::io::stdout(), &mut std::io::stderr());
    // No GPU work starts from here on, and what is still inside the driver (on Windows, a DX12
    // adapter lookup that outlived its deadline and went on on the CPU) gets a short, bounded
    // time to leave before the process ends (#620, #6489). It can't be given up on, so past the
    // wait the process ends anyway, as the desktop app does.
    lightcraft_engine::gpu::begin_shutdown();
    if !lightcraft_engine::gpu::wait_idle(GPU_EXIT_WAIT) {
        eprintln!("lightcraft-cli: GPU work is still inside the driver after {}s; exiting anyway", GPU_EXIT_WAIT.as_secs());
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// How long the CLI waits for GPU work still in the driver before it ends (the desktop app's
/// quit waits the same).
const GPU_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
