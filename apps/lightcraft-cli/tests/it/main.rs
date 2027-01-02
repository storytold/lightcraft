//! The integration tests, one module per file, linked into one test binary.

mod cli;
mod man_and_completions;
mod mcp_empty_folder;
mod mcp_shutdown;
#[cfg(target_os = "linux")]
mod no_thread_pool;
mod upright_round_trip;

/// Nextest archives relocate the executable; plain Cargo uses its compile-time path.
fn binary() -> std::ffi::OsString {
    std::env::var_os("NEXTEST_BIN_EXE_lightcraft_cli").unwrap_or_else(|| env!("CARGO_BIN_EXE_lightcraft-cli").into())
}
