//! `cargo xtask widgets`: holds the desktop's design-system findings at their recorded counts.
//!
//! The suite's checker (craft-design-lint) reads the sources `design-lint.toml` names for literal sizes, named
//! colour constants, style changes and stock tooltips. `design-lint.baseline.toml` records how many of each a file
//! had when the check was added; a count may fall and never rise. New chrome takes its sizes and colours from theme
//! tokens; content that is not chrome (a photo's pixels, a label colour the user chose) carries a
//! `// design: allow(<reason>)` marker.
//!
//! This is the syntax half of the suite's lint. The clippy half (the generated `clippy.toml` block that refuses
//! stock egui widgets and raw colour constructors) is not adopted yet: the app still has such calls.

use std::path::Path;

use craft_design_lint::{Baseline, Config, check};

const CONFIG: &str = "design-lint.toml";
const BASELINE: &str = "design-lint.baseline.toml";
const HEADER: &str = "# The desktop's design-system findings per file and rule, read by `cargo xtask widgets`.\n# A count may fall and never rise; after removing findings, record the lower counts with `cargo xtask widgets --write`.\n\n";
const USAGE: &str = "usage: cargo xtask widgets [--list | --write]";

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    let config = Config::load(&root.join(CONFIG)).map_err(|e| e.to_string())?;
    let baseline = root.join(BASELINE);
    match args {
        [] => {
            let report = check(&config, root).map_err(|e| e.to_string())?;
            let result = Baseline::load(&baseline).map_err(|e| e.to_string())?.check(&report);
            print!("{}", result.render());
            if result.exit_code() == 0 {
                Ok(())
            } else {
                Err(format!(
                    "design-system findings above {BASELINE}: take the size or colour from a theme token, or see `cargo xtask widgets --list`"
                ))
            }
        }
        ["--list"] => {
            print!("{}", check(&config, root).map_err(|e| e.to_string())?.render_with_table());
            Ok(())
        }
        // after removing findings, never to admit one
        ["--write"] => {
            let report = check(&config, root).map_err(|e| e.to_string())?;
            std::fs::write(&baseline, Baseline::from_report(&report).to_toml_with_header(HEADER))
                .map_err(|e| format!("{}: {e}", baseline.display()))?;
            println!("wrote {BASELINE}: {}", report.summary_line());
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}
