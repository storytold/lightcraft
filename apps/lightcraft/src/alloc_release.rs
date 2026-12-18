//! Give memory the system allocator keeps after frees back to the system
//! ([`lightcraft_engine::memory::set_release_hook`]). The platform call lives in
//! `lightcraft-sysmem`, the workspace's only crate allowed `unsafe`.

/// Install the hook.
pub fn install() {
    lightcraft_engine::memory::set_release_hook(release);
    // (how much memory the machine has is a native call on Windows too, so it lives in the same crate)
    if let Some(ram) = lightcraft_sysmem::total_ram().and_then(|b| usize::try_from(b).ok()) {
        lightcraft_engine::memory::set_machine_ram(ram);
    }
}

fn release() {
    let _ = lightcraft_sysmem::release_free_memory();
}
