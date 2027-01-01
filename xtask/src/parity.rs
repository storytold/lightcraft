//! `cargo xtask parity`: the Lightroom parity tracker (`docs/parity-checklist.md`).
//!
//! - **Reference check** (in `ci`): every `` `cmd:<id>` `` must be a registered command (engine command specs, as
//!   listed by `lightcraft-cli commands --json`, or a UI command from `UI_COMMANDS`), every `` `ctl:<id>` `` a develop
//!   control (`lightcraft-cli controls --json`), and every repository path in backticks must exist (with `:line`
//!   inside the file). A trailing `*` matches an id prefix. Row ids must be unique and statuses valid.
//! - **Summary**: per section done / partial / missing / out of scope and the share of P0 and P1 rows done;
//!   `--write` refreshes the table between the `parity:summary` markers in the document.
//! - **Gaps** (in `ci`): the ranked table of `docs/gaps.md` lists each gap number once. Two
//!   branches that both edit an entry leave both copies after a merge, and nothing else notices.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub const DOC: &str = "docs/parity-checklist.md";
pub const GAPS: &str = "docs/gaps.md";
const BEGIN: &str = "<!-- parity:summary -->";
const END: &str = "<!-- /parity:summary -->";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    Partial,
    Missing,
    OutOfScope,
}

impl Status {
    fn parse(cell: &str) -> Option<Status> {
        let c = cell.trim_start();
        [("✅", Status::Done), ("🟡", Status::Partial), ("⬜", Status::Missing), ("🚫", Status::OutOfScope)]
            .into_iter()
            .find(|(e, _)| c.starts_with(e))
            .map(|(_, s)| s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ref {
    Cmd(String),
    Ctl(String),
    /// Repository-relative path, optional 1-based line.
    Path(String, Option<usize>),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub tier: String,
    pub status: Status,
    pub section: String,
    /// 1-based line in the document.
    pub line: usize,
    /// The row's `` `cmd:<id>` `` references.
    pub cmds: Vec<String>,
    /// A hand-written RFC-0052 `` `headless:<value>` `` and `` `reach:<class>` ``, if any.
    pub headless: Option<String>,
    pub reach: Option<String>,
}

#[derive(Debug, Default)]
pub struct Doc {
    pub rows: Vec<Row>,
    /// (line, reference) for every reference anywhere in the document.
    pub refs: Vec<(usize, Ref)>,
    pub errors: Vec<String>,
}

fn is_row_id(s: &str) -> bool {
    let Some((prefix, rest)) = s.split_once('-') else { return false };
    matches!(prefix, "LR" | "LRC" | "MENU" | "KEY" | "KEYC")
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

/// Directories whose paths are checked (others, e.g. the local-only `plan/`, are ignored).
const CHECKED_DIRS: &[&str] = &["crates/", "apps/", "docs/", "xtask/", "assets/"];

/// A concrete id (not a placeholder such as `cmd:<id>` in prose).
fn concrete(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '*'))
}

fn classify(span: &str) -> Option<Ref> {
    if let Some(id) = span.strip_prefix("cmd:").filter(|id| concrete(id)) {
        return Some(Ref::Cmd(id.to_string()));
    }
    if let Some(id) = span.strip_prefix("ctl:").filter(|id| concrete(id)) {
        return Some(Ref::Ctl(id.to_string()));
    }
    if CHECKED_DIRS.iter().any(|d| span.starts_with(d)) && !span.contains(' ') {
        return Some(match span.rsplit_once(':') {
            Some((p, l)) if l.parse::<usize>().is_ok() => Ref::Path(p.to_string(), l.parse().ok()),
            _ => Ref::Path(span.to_string(), None),
        });
    }
    None
}

/// Inline-code spans of one line (single backticks).
fn code_spans(line: &str) -> Vec<&str> {
    line.split('`').skip(1).step_by(2).collect()
}

pub fn parse(md: &str) -> Doc {
    let mut doc = Doc::default();
    let mut section = String::new();
    let mut seen = HashSet::new();
    let mut in_comment = false;
    for (i, line) in md.lines().enumerate() {
        let n = i + 1;
        let t = line.trim();
        if t.starts_with("<!--") && !t.contains("-->") {
            in_comment = true;
        }
        if in_comment {
            in_comment = !t.contains("-->");
            continue;
        }
        if let Some(h) = t.strip_prefix("## ") {
            section = h.trim().to_string();
            continue;
        }
        for span in code_spans(line) {
            if let Some(r) = classify(span) {
                doc.refs.push((n, r));
            }
        }
        if !t.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = t.trim_matches('|').split('|').map(str::trim).collect();
        let Some(id) = cells.first().copied().filter(|c| is_row_id(c)) else { continue };
        if cells.len() < 6 {
            doc.errors.push(format!("{DOC}:{n}: {id}: expected 6 columns (Id | Feature | Tier | Status | Evidence | Notes)"));
            continue;
        }
        let Some(status) = Status::parse(cells[3]) else {
            doc.errors.push(format!("{DOC}:{n}: {id}: status `{}` is not one of ✅ 🟡 ⬜ 🚫", cells[3]));
            continue;
        };
        if !seen.insert(id.to_string()) {
            doc.errors.push(format!("{DOC}:{n}: duplicate id {id}"));
        }
        let spans = code_spans(line);
        let cmds = spans.iter().filter_map(|s| s.strip_prefix("cmd:")).filter(|id| concrete(id)).map(str::to_string).collect();
        for key in ["headless:", "reach:"] {
            if spans.iter().filter(|s| s.starts_with(key)).count() > 1 {
                doc.errors.push(format!("{DOC}:{n}: {id}: `{key}` appears more than once"));
            }
        }
        let field = |key: &str| spans.iter().find_map(|s| s.strip_prefix(key)).map(str::to_string);
        doc.rows.push(Row {
            id: id.to_string(),
            tier: cells[2].to_string(),
            status,
            section: section.clone(),
            line: n,
            cmds,
            headless: field("headless:"),
            reach: field("reach:"),
        });
    }
    doc
}

/// Ids in the menu tables (`("view.detail", "Detail", Some("D"), "View"),` lines): the language
/// commands live in their own table, one per language in the i18n language list.
pub fn ui_command_ids(menus_rs: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for table in ["pub const UI_COMMANDS", "pub const LANGUAGE_COMMANDS"] {
        let Some(start) = menus_rs.find(table) else { continue };
        let body = &menus_rs[start..];
        let body = &body[..body.find("];").unwrap_or(body.len())];
        ids.extend(body.lines().filter_map(|l| l.trim().strip_prefix("(\"")).filter_map(|l| l.split_once('"').map(|(id, _)| id.to_string())));
    }
    ids
}

/// The source of the UI menu module: `menus.rs` and every `.rs` file under `menus/`, so the
/// tables are found in whichever file of the module holds them.
pub fn menu_sources(ui_src: &Path) -> Result<String, String> {
    let mut text = std::fs::read_to_string(ui_src.join("menus.rs")).map_err(|e| format!("menus.rs: {e}"))?;
    let mut dirs = vec![ui_src.join("menus")];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    for path in files {
        text.push('\n');
        text.push_str(&std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    Ok(text)
}

fn known(set: &BTreeSet<String>, id: &str) -> bool {
    match id.strip_suffix('*') {
        Some(prefix) => set.iter().any(|s| s.starts_with(prefix)),
        None => set.contains(id),
    }
}

/// Whether a `cmd:` reference names only engine commands. A wildcard that also matches a UI-only id
/// (a `UI_COMMANDS` id the engine doesn't run) is refused: the CLI and MCP can't run all it reaches.
fn engine_only(id: &str, engine: &BTreeSet<String>, ui: &BTreeSet<String>) -> bool {
    let reaches_ui_only = |prefix: &str| ui.iter().any(|u| u.starts_with(prefix) && !engine.contains(u));
    known(engine, id) && !id.strip_suffix('*').is_some_and(reaches_ui_only)
}

/// Reference problems (empty = OK). `file_lines` returns a repository file's line count (None = missing).
pub fn check(doc: &Doc, commands: &BTreeSet<String>, controls: &BTreeSet<String>, file_lines: impl Fn(&str) -> Option<usize>) -> Vec<String> {
    let mut out = doc.errors.clone();
    for (n, r) in &doc.refs {
        match r {
            Ref::Cmd(id) if !known(commands, id) => out.push(format!("{DOC}:{n}: unknown command `cmd:{id}`")),
            Ref::Ctl(id) if !known(controls, id) => out.push(format!("{DOC}:{n}: unknown develop control `ctl:{id}`")),
            Ref::Path(p, line) => match (file_lines(p), line) {
                (None, _) => out.push(format!("{DOC}:{n}: missing path `{p}`")),
                (Some(len), Some(l)) if *l == 0 || *l > len => out.push(format!("{DOC}:{n}: `{p}:{l}` is past the end ({len} lines)")),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// A row's RFC-0052 `headless:` value and `reach:`.
///
/// `yes` is computed, never written: a done or partial row is `yes` when it cites at least one
/// `` `cmd:` `` and every one is an engine command (`lightcraft-cli commands`, the registry the CLI
/// and the MCP server load). A `UI_COMMANDS` id makes a row live in the desktop app only, so it
/// doesn't count, and a wildcard that also matches such an id doesn't count either. Otherwise the row
/// keeps its hand-written `` `headless:no` ``/`` `headless:partial` `` with a `` `reach:window` ``,
/// `` `reach:os` `` or `` `reach:engine-gap` ``, or is `unknown`.
pub fn headless(row: &Row, engine: &BTreeSet<String>, ui: &BTreeSet<String>) -> Result<(&'static str, Option<&'static str>), String> {
    let computed =
        matches!(row.status, Status::Done | Status::Partial) && !row.cmds.is_empty() && row.cmds.iter().all(|c| engine_only(c, engine, ui));
    let at = format!("{DOC}:{}: {}", row.line, row.id);
    let reach = match row.reach.as_deref() {
        None => None,
        Some("window") => Some("window"),
        Some("os") => Some("os"),
        Some("engine-gap") => Some("engine-gap"),
        Some(other) => return Err(format!("{at}: `reach:{other}` is not window, os or engine-gap")),
    };
    match (row.headless.as_deref(), reach) {
        (None, None) => Ok((if computed { "yes" } else { "unknown" }, None)),
        (None, Some(_)) => Err(format!("{at}: `reach:` needs `headless:no` or `headless:partial`")),
        (Some("yes"), _) => Err(format!("{at}: `headless:yes` is never written: a row is yes when every `cmd:` it cites is an engine command")),
        (Some("unknown"), None) => Ok(("unknown", None)),
        (Some(v @ ("no" | "partial")), None) => Err(format!("{at}: `headless:{v}` needs a `reach:`")),
        (Some("no"), Some(_)) if computed => Err(format!("{at}: `headless:no`, but every `cmd:` it cites is an engine command (yes, or partial)")),
        (Some("no"), r) => Ok(("no", r)),
        (Some("partial"), r) => Ok(("partial", r)),
        (Some(other), _) => Err(format!("{at}: `headless:{other}` is not no, partial or unknown")),
    }
}

/// Hand-mark problems ([`headless`] errors) of every row.
pub fn check_headless(doc: &Doc, engine: &BTreeSet<String>, ui: &BTreeSet<String>) -> Vec<String> {
    doc.rows.iter().filter_map(|r| headless(r, engine, ui).err()).collect()
}

/// The RFC-0052 summary line: rows by `headless:` value, `no` split by `reach:`.
pub fn headless_line(doc: &Doc, engine: &BTreeSet<String>, ui: &BTreeSet<String>) -> String {
    let values: Vec<(&str, Option<&str>)> = doc.rows.iter().map(|r| headless(r, engine, ui).unwrap_or(("unknown", None))).collect();
    let count = |v: &str| values.iter().filter(|h| h.0 == v).count();
    let no = |r: &str| values.iter().filter(|h| h.0 == "no" && h.1 == Some(r)).count();
    format!(
        "Headless ([RFC-0052](https://github.com/storytold/craft-contrib/blob/main/rfcs/0052-headless-reach.md), computed from the `cmd:` references): **{} yes**, {} no (window {}, os {}, engine-gap {}), {} partial, {} unknown of {} rows.",
        count("yes"),
        count("no"),
        no("window"),
        no("os"),
        no("engine-gap"),
        count("partial"),
        count("unknown"),
        values.len()
    )
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub done: usize,
    pub partial: usize,
    pub missing: usize,
    pub oos: usize,
    pub p0: (usize, usize),
    pub p1: (usize, usize),
}

impl Counts {
    fn add(&mut self, r: &Row) {
        match r.status {
            Status::Done => self.done += 1,
            Status::Partial => self.partial += 1,
            Status::Missing => self.missing += 1,
            Status::OutOfScope => self.oos += 1,
        }
        let done = usize::from(r.status == Status::Done);
        match r.tier.as_str() {
            "P0" => self.p0 = (self.p0.0 + done, self.p0.1 + 1),
            "P1" => self.p1 = (self.p1.0 + done, self.p1.1 + 1),
            _ => {}
        }
    }
}

/// Per-section counts in document order, plus the total.
pub fn summarize(doc: &Doc) -> (Vec<(String, Counts)>, Counts) {
    let mut sections: Vec<(String, Counts)> = Vec::new();
    let mut total = Counts::default();
    for r in &doc.rows {
        if sections.last().is_none_or(|(s, _)| *s != r.section) {
            sections.push((r.section.clone(), Counts::default()));
        }
        #[allow(clippy::expect_used)] // either non-empty above or a section was just pushed
        sections.last_mut().expect("pushed").1.add(r);
        total.add(r);
    }
    (sections, total)
}

fn pct((done, n): (usize, usize)) -> String {
    match (done * 100 + n / 2).checked_div(n) {
        Some(p) => format!("{done}/{n} ({p}%)"),
        None => "—".into(),
    }
}

pub fn summary_table(doc: &Doc) -> String {
    let (sections, total) = summarize(doc);
    let mut s = String::from("| Section | ✅ | 🟡 | ⬜ | 🚫 | P0 done | P1 done |\n|---|---:|---:|---:|---:|---:|---:|\n");
    let row =
        |name: &str, c: &Counts| format!("| {name} | {} | {} | {} | {} | {} | {} |\n", c.done, c.partial, c.missing, c.oos, pct(c.p0), pct(c.p1));
    for (name, c) in &sections {
        s += &row(name, c);
    }
    s += &row("**Total**", &total);
    s += &format!("\n{}\n", weighted_line(doc));
    s
}

/// Weighted completion of the in-scope rows (✅ = 1, 🟡 = ½, ⬜ = 0; 🚫 left out) for `tier`
/// (`None` = all): (percent, rows).
pub fn weighted(doc: &Doc, tier: Option<&str>) -> (f64, usize) {
    let rows: Vec<&Row> = doc.rows.iter().filter(|r| r.status != Status::OutOfScope && tier.is_none_or(|t| r.tier == t)).collect();
    let score: f64 = rows
        .iter()
        .map(|r| match r.status {
            Status::Done => 1.0,
            Status::Partial => 0.5,
            _ => 0.0,
        })
        .sum();
    (if rows.is_empty() { 0.0 } else { score * 100.0 / rows.len() as f64 }, rows.len())
}

/// "Weighted completion: 65.7% of 500 rows (P0 …, P1 …, P2 …)".
pub fn weighted_line(doc: &Doc) -> String {
    let (all, n) = weighted(doc, None);
    let tiers: Vec<String> = ["P0", "P1", "P2"]
        .iter()
        .filter_map(|t| Some(weighted(doc, Some(t))).filter(|w| w.1 > 0).map(|(p, n)| format!("{t} {p:.1}% of {n}")))
        .collect();
    format!("Weighted completion (✅ = 1, 🟡 = ½, 🚫 left out): **{all:.1}%** of {n} in-scope rows — {}.", tiers.join(" · "))
}

/// Replace the summary between the markers.
pub fn with_summary(md: &str, table: &str) -> Option<String> {
    let b = md.find(BEGIN)? + BEGIN.len();
    let e = md[b..].find(END)? + b;
    Some(format!("{}\n{}{}", &md[..b], table, &md[e..]))
}

/// Gap numbers listed more than once in the `## Ranked` table of `docs/gaps.md` (a row's first
/// cell is its number, `B` marking a beta blocker: `| 10 B | …`).
pub fn check_gaps(md: &str) -> Vec<String> {
    let mut first: HashMap<u32, usize> = HashMap::new();
    let mut problems = Vec::new();
    let mut ranked = false;
    for (i, line) in md.lines().enumerate() {
        if let Some(heading) = line.strip_prefix("## ") {
            ranked = heading.trim() == "Ranked";
            continue;
        }
        let Some(cell) = line.strip_prefix('|').and_then(|r| r.split('|').next()) else { continue };
        let cell = cell.trim();
        let Ok(n) = cell.strip_suffix(" B").unwrap_or(cell).trim().parse::<u32>() else { continue };
        if !ranked {
            continue;
        }
        match first.get(&n) {
            Some(at) => problems.push(format!("{GAPS}:{}: gap {n} is listed again (first at line {at}): keep one row per gap", i + 1)),
            None => {
                first.insert(n, i + 1);
            }
        }
    }
    problems
}

/// The header's `**Changes:**` field: only this link.
const CHANGES_LINK: &str = "**Changes:** [revision history](#revision-history)";

/// A doc whose header (the lines before its first `## ` heading) carries a `Last updated` date or a
/// change note (a `Change` field, or a `Changes` field holding more than [`CHANGES_LINK`], or followed by another field): every
/// PR that touches the doc would edit that one line and conflict with every other open PR. Changes
/// go in the doc's `## Revision history` table instead.
pub fn check_header(path: &str, md: &str) -> Option<String> {
    let (i, _) = md.lines().enumerate().take_while(|(_, l)| !l.starts_with("## ")).find(|(_, l)| {
        l.contains("**Last updated:**") || l.contains("**Change:**") || {
            // The `Changes` field must be exactly the link, and the line's last field: text after
            // it (`… · 2026-11-05: gap closed`) is a change note too.
            let fields: Vec<&str> = l.split(" · ").map(|f| f.trim_start_matches("> ").trim()).collect();
            fields.iter().enumerate().any(|(i, f)| f.starts_with("**Changes:**") && (*f != CHANGES_LINK || i + 1 < fields.len()))
        }
    })?;
    Some(format!(
        "{path}:{}: the header has a `Last updated` date or a change note: keep `{CHANGES_LINK}` there and add a row to the doc's revision history instead",
        i + 1
    ))
}

fn check_headers(root: &Path) -> Result<Vec<String>, String> {
    let mut files: Vec<String> = std::fs::read_dir(root.join("docs"))
        .map_err(|e| format!("docs: {e}"))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".md"))
        .map(|n| format!("docs/{n}"))
        .collect();
    files.sort();
    files.push("ROADMAP.md".into());
    let mut problems = Vec::new();
    for f in files {
        let md = std::fs::read_to_string(root.join(&f)).map_err(|e| format!("{f}: {e}"))?;
        problems.extend(check_header(&f, &md));
    }
    Ok(problems)
}

fn registry(what: &str) -> Result<BTreeSet<String>, String> {
    let out = crate::cargo()
        .args(["run", "-q", "-p", "lightcraft-cli", "--", what, "--json"])
        .output()
        .map_err(|e| format!("lightcraft-cli {what}: {e}"))?;
    if !out.status.success() {
        return Err(format!("lightcraft-cli {what} --json failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("lightcraft-cli {what}: bad JSON: {e}"))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(str::to_string)).collect())
}

/// Most bytes of a file the document may point at (a source file or a doc, never a device or a log).
const MAX_REFERENCED_BYTES: u64 = 16 << 20;

/// Count the lines of a regular file inside the checkout, up to [`MAX_REFERENCED_BYTES`].
/// A directory inside the checkout has no lines.
fn referenced_lines(full: &Path, root: Option<&Path>) -> Option<usize> {
    use std::io::Read;
    let real = std::fs::canonicalize(full).ok()?;
    if !root.is_some_and(|r| real.starts_with(r)) {
        return None;
    }
    let meta = std::fs::metadata(&real).ok()?;
    if meta.is_dir() {
        return Some(0);
    }
    if !meta.is_file() || meta.len() > MAX_REFERENCED_BYTES {
        return None;
    }
    let file = std::fs::File::open(&real).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_REFERENCED_BYTES + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX_REFERENCED_BYTES).then(|| text.lines().count())
}

pub fn run(root: &Path, write: bool) -> Result<(), String> {
    let path = root.join(DOC);
    let md = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc = parse(&md);
    let menus = menu_sources(&root.join("crates/ui-egui/src"))?;
    let engine = registry("commands")?;
    let ui: BTreeSet<String> = ui_command_ids(&menus).into_iter().collect();
    let mut commands = engine.clone();
    commands.extend(ui.iter().cloned());
    let controls = registry("controls")?;
    let real_root = std::fs::canonicalize(root).ok();
    let mut problems = check(&doc, &commands, &controls, |p| referenced_lines(&root.join(p), real_root.as_deref()));
    let gaps = std::fs::read_to_string(root.join(GAPS)).map_err(|e| format!("{GAPS}: {e}"))?;
    problems.extend(check_gaps(&gaps));
    problems.extend(check_headers(root)?);
    problems.extend(check_headless(&doc, &engine, &ui));

    let table = format!("{}\n{}\n", summary_table(&doc), headless_line(&doc, &engine, &ui));
    println!("Lightroom parity ({DOC}): {} rows, {} references\n", doc.rows.len(), doc.refs.len());
    print!("{table}");
    if write {
        let new = with_summary(&md, &table).ok_or_else(|| format!("{DOC}: summary markers `{BEGIN}` … `{END}` not found"))?;
        if new != md {
            std::fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
            println!("\nupdated the summary in {DOC}");
        }
    } else if with_summary(&md, &table).is_some_and(|new| new != md) {
        println!("\nnote: the summary in {DOC} is stale — run `cargo xtask parity --write`");
    }
    // Ids from the local Lightroom reference that have no row yet (plan/ is local-only, so only a warning).
    let catalog = root.join("plan/lightroom/03-feature-catalog.md");
    if let Ok(cat) = std::fs::read_to_string(&catalog) {
        let have: HashSet<&str> = doc.rows.iter().map(|r| r.id.as_str()).collect();
        let missing: Vec<&str> = cat
            .lines()
            .filter_map(|l| l.trim().strip_prefix("| ")?.split(['|', ' ']).next())
            .filter(|id| id.starts_with("LR-") && !have.contains(id))
            .collect();
        if !missing.is_empty() {
            println!("\nwarning: catalog ids without a row: {}", missing.join(", "));
        }
    }
    if problems.is_empty() {
        println!("\nOK: every command, control and path referenced in {DOC} exists; {GAPS} lists each gap once.");
        Ok(())
    } else {
        println!();
        for p in &problems {
            println!("  - {p}");
        }
        Err(format!("{} problem(s) in {DOC} / {GAPS}", problems.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# Tracker

Prose mentioning `cmd:edit.undo`, placeholders `cmd:<id>` / `ctl:` and `plan/lightroom/03.md` (not checked) and `rating:3`.

<!-- parity:summary -->
old
<!-- /parity:summary -->

<!--
| LR-IGNORED-ROW | in a comment | P0 | ✅ | `cmd:nope` | |
-->

## A. Import (IMP)

| Id | Feature | Tier | Status | Evidence | Missing / notes |
|---|---|---|---|---|---|
| LR-IMP-ONE | One | P0 | ✅ | `cmd:library.import`, `crates/engine/src/import.rs:12` | |
| LR-IMP-TWO | Two | P1 | 🟡 | `ctl:light.*` | partial |
| LR-IMP-THREE | Three | OOS | 🚫 | | |

| Action | Ours | Theirs |
|---|---|---|
| Pick flag | P | Z |

## B. Library (LIB)

| Id | Feature | Tier | Status | Evidence | Missing / notes |
|---|---|---|---|---|---|
| LR-LIB-ONE | One | P0 | ⬜ | `cmd:album.nope` | |
| LR-LIB-ONE | Dup | P1 | done | | |
| KEY-SHORT | too | few |
";

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_rows_sections_and_statuses() {
        let d = parse(SAMPLE);
        let ids: Vec<&str> = d.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["LR-IMP-ONE", "LR-IMP-TWO", "LR-IMP-THREE", "LR-LIB-ONE"]);
        assert_eq!(d.rows[0].section, "A. Import (IMP)");
        assert_eq!(d.rows[3].section, "B. Library (LIB)");
        assert_eq!(d.rows[1].status, Status::Partial);
        assert_eq!(d.rows[2].status, Status::OutOfScope);
        assert_eq!(d.rows[1].tier, "P1");
        // the bad-status duplicate and the short row are errors; the comment row is ignored
        assert_eq!(d.errors.len(), 2, "{:?}", d.errors);
        assert!(d.errors.iter().any(|e| e.contains("status `done`")));
        assert!(d.errors.iter().any(|e| e.contains("KEY-SHORT")));
    }

    #[test]
    fn gaps_are_listed_once() {
        let md = "\
# Gaps

## Ranked

| # | Gap | Hours |
|---:|---|---:|
| 1 B | one | 3 |
| 2 | two | 4 |
| 2 | two, as the other branch left it | 5 |
| 10 B | ten | 6 |
| 10 B | ten again | 6 |

## Closed recently

| # | Gap |
|---|---|
| 1 | an old one, numbered as it was |
";
        let p = check_gaps(md);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains(":9: gap 2 is listed again (first at line 8)"), "{p:?}");
        assert!(p[1].contains(":11: gap 10 is listed again (first at line 10)"), "{p:?}");
        assert!(check_gaps("## Ranked\n\n| 1 | a |\n| 2 B | b |\n").is_empty());
    }

    #[test]
    fn header_without_dates_or_change_notes() {
        let ok = "# Doc\n\n> **Last reviewed:** 2026-10-10 · **Changes:** [revision history](#revision-history)\n\n## A\n\n**Change:** in the body is fine\n";
        assert_eq!(check_header("docs/a.md", ok), None);
        let dated = "# Doc\n\n> **Last reviewed:** 2026-10-10 · **Last updated:** 2026-11-05\n\n## A\n";
        assert!(check_header("docs/a.md", dated).is_some_and(|p| p.starts_with("docs/a.md:3: ")));
        let noted = "# Doc\n> **Change:** minor (x)\n";
        assert!(check_header("docs/b.md", noted).is_some_and(|p| p.starts_with("docs/b.md:2: ")));
        let in_link = "# Doc\n> **Changes:** [revision history](#revision-history) (2026-11-05: x)\n";
        assert!(check_header("docs/c.md", in_link).is_some_and(|p| p.starts_with("docs/c.md:2: ")));
        let trailing = "# Doc\n> **Changes:** [revision history](#revision-history) · 2026-11-05: gap closed\n";
        assert!(check_header("docs/e.md", trailing).is_some_and(|p| p.starts_with("docs/e.md:2: ")));
        let instead = "# Doc\n> **Last reviewed:** 2026-10-10 · **Changes:** minor (x)\n";
        assert!(check_header("docs/d.md", instead).is_some());
    }

    #[test]
    fn counts_lines_only_inside_the_reference_root() {
        let root = std::fs::canonicalize(crate::root().join("xtask")).unwrap();
        let src = root.join("src");
        assert_eq!(referenced_lines(&src, Some(&root)), Some(0));
        let manifest = root.join("Cargo.toml");
        let lines = std::fs::read_to_string(&manifest).unwrap().lines().count();
        assert_eq!(referenced_lines(&manifest, Some(&root)), Some(lines));
        assert_eq!(referenced_lines(&root, Some(&src)), None);
    }

    #[test]
    fn collects_references_everywhere() {
        let d = parse(SAMPLE);
        let refs: Vec<&Ref> = d.refs.iter().map(|(_, r)| r).collect();
        assert!(refs.contains(&&Ref::Cmd("edit.undo".into())));
        assert!(refs.contains(&&Ref::Path("crates/engine/src/import.rs".into(), Some(12))));
        assert!(refs.contains(&&Ref::Ctl("light.*".into())));
        assert!(!refs.iter().any(|r| matches!(r, Ref::Cmd(id) if id == "nope")), "comment rows are skipped");
        assert!(!refs.iter().any(|r| matches!(r, Ref::Path(p, _) if p.starts_with("plan/"))));
        assert_eq!(refs.len(), 5);
    }

    #[test]
    fn check_reports_unknown_ids_and_paths() {
        let d = parse(SAMPLE);
        let cmds = set(&["edit.undo", "library.import"]);
        let ctls = set(&["light.exposure"]);
        let problems = check(&d, &cmds, &ctls, |p| (p == "crates/engine/src/import.rs").then_some(100));
        let unknown: Vec<&String> = problems.iter().filter(|p| p.contains("unknown")).collect();
        assert_eq!(unknown.len(), 1, "{problems:?}");
        assert!(unknown[0].contains("cmd:album.nope"));
        // a line past the end of the file is stale too
        let short = check(&d, &cmds, &ctls, |_| Some(5));
        assert!(short.iter().any(|p| p.contains("import.rs:12")));
        // missing files and unknown controls
        let none = check(&d, &cmds, &set(&[]), |_| None);
        assert!(none.iter().any(|p| p.contains("missing path")));
        assert!(none.iter().any(|p| p.contains("ctl:light.*")));
    }

    #[test]
    fn summary_counts_and_rewrites_between_markers() {
        let d = parse(SAMPLE);
        let (sections, total) = summarize(&d);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].1, Counts { done: 1, partial: 1, missing: 0, oos: 1, p0: (1, 1), p1: (0, 1) });
        assert_eq!(total.p0, (1, 2));
        let table = summary_table(&d);
        assert!(table.contains("| A. Import (IMP) | 1 | 1 | 0 | 1 | 1/1 (100%) | 0/1 (0%) |"), "{table}");
        assert!(table.contains("| **Total** | 1 | 1 | 1 | 1 | 1/2 (50%) | 0/1 (0%) |"), "{table}");
        // three in-scope rows: 1 + ½ + 0
        assert_eq!(weighted(&d, None), (50.0, 3));
        assert_eq!(weighted(&d, Some("P0")), (50.0, 2));
        assert!(table.contains("**50.0%** of 3 in-scope rows — P0 50.0% of 2 · P1 50.0% of 1."), "{table}");
        let new = with_summary(SAMPLE, &table).unwrap();
        assert!(!new.contains("\nold\n"));
        assert!(new.contains(&format!("{BEGIN}\n{table}{END}")));
        assert_eq!(with_summary(&new, &table).unwrap(), new, "idempotent");
    }

    #[test]
    fn headless_is_yes_only_for_engine_commands() {
        let md = "\
## A. Rows

| Id | Feature | Tier | Status | Evidence | Notes |
|---|---|---|---|---|---|
| LR-A-ENGINE | e | P0 | ✅ | `cmd:library.import`, `cmd:develop.*` | |
| LR-A-UI | u | P0 | ✅ | `cmd:library.import`, `cmd:view.detail` | |
| LR-A-NONE | n | P0 | 🟡 | `crates/x.rs` | |
| LR-A-MISSING | m | P0 | ⬜ | `cmd:library.import` | |
| LR-A-WINDOW | w | P1 | ✅ | `cmd:view.detail` | `headless:no` `reach:window` |
| LR-A-PART | p | P1 | ✅ | `cmd:library.import` | `headless:partial` `reach:os` |
";
        let d = parse(md);
        let engine = set(&["library.import", "develop.exposure"]);
        let ui = set(&["view.detail"]);
        let v: Vec<_> = d.rows.iter().map(|r| headless(r, &engine, &ui)).collect();
        assert_eq!(v[0], Ok(("yes", None)), "every cited id is an engine command (a prefix matches too)");
        assert_eq!(v[1], Ok(("unknown", None)), "a UI_COMMANDS id doesn't make a row yes");
        assert_eq!(v[2], Ok(("unknown", None)), "no `cmd:` to look up");
        assert_eq!(v[3], Ok(("unknown", None)), "a missing feature isn't reachable");
        assert_eq!(v[4], Ok(("no", Some("window"))));
        assert_eq!(v[5], Ok(("partial", Some("os"))));
        assert!(check_headless(&d, &engine, &ui).is_empty());
        let line = headless_line(&d, &engine, &ui);
        assert!(line.contains("**1 yes**, 1 no (window 1, os 0, engine-gap 0), 1 partial, 3 unknown of 6 rows"), "{line}");
    }

    #[test]
    fn wildcard_that_reaches_a_ui_only_command_is_not_yes() {
        // `view.*` reaches the UI-only `view.detail`, which the CLI and MCP can't run; `view.z*` only
        // reaches `view.zoom`, which the engine runs too (the UI menu shows it as well).
        let engine = set(&["view.zoom", "library.import"]);
        let ui = set(&["view.detail", "view.zoom"]);
        let d = parse(
            "## S\n\n\
             | LR-S-SPAN | s | P0 | ✅ | `cmd:view.*` | |\n\
             | LR-S-ENGINE | e | P0 | ✅ | `cmd:library.*` | |\n\
             | LR-S-SHARED | h | P0 | ✅ | `cmd:view.z*` | |\n",
        );
        let v: Vec<_> = d.rows.iter().map(|r| headless(r, &engine, &ui)).collect();
        assert_eq!(v[0], Ok(("unknown", None)), "a wildcard that reaches a UI-only id isn't yes");
        assert_eq!(v[1], Ok(("yes", None)), "a wildcard over engine commands only is yes");
        assert_eq!(v[2], Ok(("yes", None)), "a UI id the engine also runs doesn't block a wildcard");
    }

    #[test]
    fn bad_headless_marks_are_refused() {
        let row = |evidence: &str| format!("## S\n\n| LR-S-X | x | P0 | ✅ | {evidence} | |\n");
        let engine = set(&["library.import"]);
        let ui = set(&["view.detail"]);
        for (evidence, want) in [
            ("`cmd:view.detail` `headless:yes`", "is never written"),
            ("`cmd:view.detail` `headless:no`", "needs a `reach:`"),
            ("`cmd:view.detail` `reach:os`", "needs `headless:no`"),
            ("`cmd:view.detail` `headless:no` `reach:desk`", "not window, os or engine-gap"),
            ("`cmd:view.detail` `headless:maybe` `reach:os`", "not no, partial or unknown"),
            ("`cmd:library.import` `headless:no` `reach:window`", "every `cmd:` it cites is an engine command"),
        ] {
            let errs = check_headless(&parse(&row(evidence)), &engine, &ui);
            assert!(errs.iter().any(|e| e.contains(want)), "{evidence}: {errs:?}");
        }
    }

    #[test]
    fn repeated_headless_or_reach_marks_are_refused() {
        let row = |evidence: &str| format!("## S\n\n| LR-S-X | x | P0 | ✅ | {evidence} | |\n");
        for evidence in
            ["`cmd:view.detail` `headless:no` `reach:window` `headless:yes`", "`cmd:view.detail` `headless:no` `reach:window` `reach:desk`"]
        {
            let errs = parse(&row(evidence)).errors;
            assert!(errs.iter().any(|e| e.contains("appears more than once")), "{evidence}: {errs:?}");
        }
        assert!(parse(&row("`cmd:view.detail` `headless:no` `reach:window`")).errors.is_empty());
    }

    #[test]
    fn reads_ui_command_ids() {
        let src = "pub const UI_COMMANDS: &[UiCommand] = &[\n    (\"view.detail\", \"Detail\", Some(\"D\"), \"View\"),\n    (\"app.about\", \"About\", None, \"\"),\n];\nfn x() { (\"not.this\", 1); }";
        assert_eq!(ui_command_ids(src), ["view.detail", "app.about"]);
        let languages =
            "pub const LANGUAGE_COMMANDS: &[UiCommand] = &[\n    (\"app.language.english\", Locale::En.name(), None, \"Edit>Language\"),\n];\n";
        assert_eq!(ui_command_ids(&format!("{languages}{src}")), ["view.detail", "app.about", "app.language.english"]);
    }

    /// The real menu tables: both are found, so every language command is a known id.
    #[test]
    fn reads_the_language_commands_from_menus_rs() {
        let ui_src = crate::root().join("crates/ui-egui/src");
        let ids = ui_command_ids(&menu_sources(&ui_src).unwrap());
        for id in ["view.detail", "app.language.english", "app.language.japanese", "app.language.simplifiedChinese", "app.language.portuguese"] {
            assert!(ids.iter().any(|known| known == id), "{id} not found");
        }
        assert_eq!(ids.iter().filter(|id| id.as_str() == "app.language.english").count(), 1, "one language command per language");
    }
}
