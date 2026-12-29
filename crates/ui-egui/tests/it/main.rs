//! The integration tests, one module per file, linked into one test binary.
//! `tests/shutdown.rs` stays a binary of its own: it closes the GPU for the whole process.

mod accessibility;
mod dialog_role;
mod docking_workflows;
mod export_dropdown_keys;
mod filmstrip_names;
mod grid_names;
mod import_template_keys;
mod landmarks;
mod local_places;
mod photo_name;
mod sidebar_branch;
mod sidebar_folders_import;
mod sidebar_names;
mod thumb_cells;
mod thumb_size_slider;
