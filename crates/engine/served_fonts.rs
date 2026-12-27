use std::path::{Path, PathBuf};

/// Apply the browser exclusions, including interface faces skipped by Embed.
pub fn select(face: &craft_fonts_build::ManifestEntry, checkout: Option<&Path>, required: bool) -> bool {
    if face.is_ui()
        || matches!(
            (face.family.as_str(), face.style.as_str()),
            ("BIZ UDPGothic" | "Noto Sans Thai" | "Noto Sans Georgian" | "Noto Sans Hebrew" | "Noto Sans CJK SC", "Regular")
        )
    {
        return false;
    }
    // Embed aborts selection on a missing font but only warns for a missing
    // licence. Filter both before selection so a partial checkout stays usable.
    required
        || checkout.is_none_or(|root| {
            [&face.file, &face.licence_file].iter().all(|file| {
                // Leave malformed paths, access errors and containment checks to Embed.
                !matches!(root.join(file).try_exists(), Ok(false))
            })
        })
}

#[cfg_attr(not(test), allow(dead_code))]
/// Generate the browser table with the same file requirements as xtask staging.
pub fn generate(dir: Option<PathBuf>, out: &Path, required: bool) -> Result<(), String> {
    let mut embed = craft_fonts_build::Embed::new().required(required);
    if let Some(root) = &dir {
        // Watch the directory so adding a previously absent font or licence rebuilds the table.
        let fonts = root.join("fonts");
        let shown = fonts.display().to_string();
        if !shown.contains(['\r', '\n']) {
            println!("cargo::rerun-if-changed={shown}");
        }
        embed = embed.dir(root);
    }
    let checkout = dir.clone();
    let entries = embed
        .filter(move |face| select(face, checkout.as_deref(), required))
        .serve(out.join("served"), "fonts/ui/")
        .write(out.join("craft_fonts_served.rs"))
        .map_err(|e| e.to_string())?;
    if required && let Some(root) = dir {
        for entry in entries {
            if !root.join(&entry.licence_file).is_file() {
                return Err(format!("missing licence for {}: {}", entry.file, entry.licence_file));
            }
        }
    }
    Ok(())
}
