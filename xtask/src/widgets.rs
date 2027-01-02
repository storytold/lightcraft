//! `cargo xtask widgets`: holds the desktop's design-system findings at their recorded counts.
//!
//! The suite's checker (craft-design-lint) reads the sources `design-lint.toml` names for literal sizes, named
//! colour constants, style changes and stock tooltips. `design-lint.baseline.toml` records how many of each a file
//! had when the check was added; a count may fall and never rise. New chrome takes its sizes and colours from theme
//! tokens; content that is not chrome (a photo's pixels, a label colour the user chose) carries a
//! `// design: allow(<reason>)` marker.
//!
//! A count that fell is not an error: the check prints a hint and passes, and the change that removed the findings
//! records the lower count with `--write`. Failing on it would break `main` when two changes lower the same file.
//!
//! This is the syntax half of the suite's lint. The clippy half (the generated `clippy.toml` block that refuses
//! stock egui widgets and raw colour constructors) is not adopted yet: the app still has such calls.

use std::path::Path;

use craft_design_lint::{Baseline, Config, Report, check};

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
            // The checker names its own command line for lowering a count; this repository's is the xtask.
            print!("{}", result.render().replace("`check --write-baseline`", "`cargo xtask widgets --write`"));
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
        // records the counts again after findings were removed; a rise or a file that does not parse is refused
        ["--write"] => {
            let report = check(&config, root).map_err(|e| e.to_string())?;
            let recorded = Baseline::load(&baseline).map_err(|e| e.to_string())?;
            let lowered = lowered_baseline(&recorded, &report).map_err(|rises| {
                print!("{rises}");
                format!("not writing {BASELINE}: a count rose or a file does not parse")
            })?;
            std::fs::write(&baseline, lowered.to_toml_with_header(HEADER)).map_err(|e| format!("{}: {e}", baseline.display()))?;
            println!("wrote {BASELINE}: {}", report.summary_line());
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

/// The baseline `--write` may record: the counts of `report`, when none is above `recorded` and every file parses.
/// A recorded count only falls: a rise is a finding to remove, and a file that does not parse would drop its counts,
/// so either is an error: the checker's list of them.
fn lowered_baseline(recorded: &Baseline, report: &Report) -> Result<Baseline, String> {
    let result = recorded.check(report);
    if result.exit_code() == 0 { Ok(Baseline::from_report(report)) } else { Err(result.render()) }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use craft_design_lint::{Baseline, Finding, Report};

    use super::lowered_baseline;

    fn report(findings: &[(&str, &'static str)]) -> Report {
        let findings =
            findings.iter().map(|(path, rule)| Finding { path: PathBuf::from(path), ..Finding::new(rule, 1, 1, 1, String::new()) }).collect();
        Report { findings, ..Report::default() }
    }

    #[test]
    fn write_records_a_fall_and_refuses_a_rise_or_a_file_that_does_not_parse() {
        let two = Baseline::parse(Path::new("baseline.toml"), "[\"a.rs\"]\nstyle-mutation = 2\n").unwrap();
        let fallen = lowered_baseline(&two, &report(&[("a.rs", "style-mutation")])).unwrap();
        assert_eq!(fallen.count("a.rs", "style-mutation"), 1);

        assert!(lowered_baseline(&two, &report(&[("a.rs", "style-mutation"); 3])).is_err());
        // A count that moves to another file is a rise there, though the total is unchanged.
        assert!(lowered_baseline(&two, &report(&[("a.rs", "style-mutation"), ("b.rs", "style-mutation")])).is_err());
        assert!(lowered_baseline(&two, &report(&[("a.rs", "parse")])).is_err());
    }
}
