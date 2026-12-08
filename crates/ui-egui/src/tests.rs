fn settle_timeout_for_instrumentation(instrumented: bool) -> std::time::Duration {
    std::time::Duration::from_secs(if instrumented { 600 } else { 120 })
}

fn ui_settle_timeout() -> std::time::Duration {
    settle_timeout_for_instrumentation(std::env::var_os("LLVM_PROFILE_FILE").is_some())
}

#[test]
fn settle_budget_only_expands_for_llvm_coverage_runs() {
    assert_eq!(settle_timeout_for_instrumentation(false), std::time::Duration::from_secs(120));
    assert_eq!(settle_timeout_for_instrumentation(true), std::time::Duration::from_secs(600));
}

mod activity;
mod aidefringe;
mod album_picker;
mod album_remove;
mod alt_preview;
mod appearance;
mod before_after;
mod browse_active;
mod bursts;
mod button;
mod canvas_keys;
mod canvas_pan;
mod capture_time;
mod carried_right_click;
mod carried_text_field_menu;
mod color_mixer;
mod compare;
mod copy_paste_dialogs;
mod covered_escape;
mod crop_rotate;
mod crop_tool;
mod curve;
mod date_picker;
mod dialog_copy;
mod dialog_fit;
mod dialog_primary;
mod dialog_settings;
mod dialog_settings_blur_count;
mod dialog_settings_filter;
mod dialog_settings_keyboard_contract;
mod dialog_settings_keyboard_guards;
mod dialog_settings_popup_contract;
mod dialog_settings_text;
mod dialog_tab;
mod dialogs;
mod disk_space;
mod docking_acceptance;
mod drag_contract;
mod drop_import;
mod edit_layout;
mod empty_library;
mod error_kinds;
mod export_dropdowns;
mod filmstrip;
mod filmstrip_drag;
mod find_similar;
mod focus_point;
mod folder_drop;
mod gpu_warm_up;
mod grading;
mod grid;
mod grid_badges;
mod grid_drag;
mod guided_guides;
mod histogram_drag;
#[cfg(not(target_arch = "wasm32"))]
mod immich;
mod import_recipe;
mod import_scan_note;
mod import_thumbnails;
mod import_tooltip;
mod info_dialogs;
mod keymap;
mod keyword_files;
mod keyword_list;
mod keyword_set;
mod keyword_sidebar;
mod keywording;
mod labels;
mod launch_library;
mod layout_image;
mod lens_lookup;
mod lens_offer;
mod library_problem;
mod lifecycle_037;
mod lightroom_destination;
mod lights_out;
mod looping_albums;
mod map_esri;
mod map_filmstrip;
mod map_filter;
mod map_geotag;
mod map_info;
mod map_keys;
mod map_locations;
mod map_tracks;
mod mask_effects;
mod masking;
mod masking_layout;
mod menubar;
mod merge_preview;
mod missing_sweep;
mod mode_dropdowns;
mod move_folder;
mod offline;
mod open_lightroom;
mod panel_keys;
mod panel_restore;
pub(super) mod panels;
mod ported_fills;
mod preset_favorites;
mod preset_import;
mod preview_limit;
mod print;
mod profile_menu;
mod profiles_layout;
mod progress;
mod quit_unsaved;
mod rating;
mod recheck;
mod reduce_motion;
mod rename_person;
mod rules_editor;
mod rules_reorder;
mod sam_setup;
mod scan_probes;
mod scroll;
mod slider_cancel;
mod slider_reset;
mod slideshow;
mod solo_sections;
mod space_hand;
mod spot_stroke;
mod switch_library;
mod sync;
mod tallies;
mod temp_slider;
mod text_prompt;
mod thumb;
mod titlebar;
mod tool_overlay;
mod unsaved;
mod view_cost;
mod wb_selector;
mod welcome;
mod zoom;
mod zoom_keys;

pub(super) mod fixtures;
pub(super) mod render_fixtures;

mod port_screenshots;
mod real_journey;
