//! Calendar helpers for ISO 8601 local times (`2026-09-30T14:05:00`): seconds ↔ civil date,
//! weekday and month names, shifting a time by an offset, and grouping a photo list into runs of
//! the same day / month / year (the date headers of the photo grid).

use chrono::Datelike;
use serde::{Deserialize, Serialize};

use crate::query::folder_key;
pub use crate::stacks::iso_seconds;
use crate::{Catalog, PhotoId, SortKey};

pub const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Unix seconds → `YYYY-MM-DDTHH:MM:SS` (UTC, proleptic Gregorian). A time outside chrono's year
/// range still converts: the calendar repeats every 400 years, so the instant is moved into range
/// by whole cycles and only the year is carried (matching the old `civil_from_days`), rather than
/// resetting to the epoch. The callers here stay well inside years 0000–9999.
pub fn civil(secs: i64) -> String {
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (cycles, rest) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    // `rest + 719_163` (1970-01-01 is CE day 719_163) is always a valid CE day, and `sod` < 86_400.
    let date = i32::try_from(rest + 719_163).ok().and_then(chrono::NaiveDate::from_num_days_from_ce_opt);
    let time = u32::try_from(sod).ok().and_then(|s| chrono::NaiveTime::from_num_seconds_from_midnight_opt(s, 0));
    match (date, time) {
        (Some(d), Some(t)) => {
            let y = i128::from(d.year()) + i128::from(cycles) * 400;
            let y = i64::try_from(y).unwrap_or(if y < 0 { i64::MIN } else { i64::MAX });
            // `{:04}` rather than `%Y`, which writes a `+` before years past 9999 (the old `{y:04}` did not).
            format!("{y:04}-{}", d.and_time(t).format("%m-%dT%H:%M:%S"))
        }
        _ => "1970-01-01T00:00:00".to_string(), // unreachable
    }
}

/// Weekday name of an ISO date (`None` if it doesn't parse).
pub fn weekday(iso: &str) -> Option<&'static str> {
    let days = iso_seconds(iso.get(..10)?)?.div_euclid(86_400);
    let date = chrono::NaiveDate::from_num_days_from_ce_opt(i32::try_from(days.checked_add(719_163)?).ok()?)?;
    Some(WEEKDAYS[date.weekday().num_days_from_monday() as usize])
}

/// Shift an ISO time by `secs`, keeping anything after the seconds (fractions, zone) as it was.
/// A date without a time gets one. `None` if it doesn't parse, or if the result leaves years
/// 0000–9999 (an ISO date here has four year digits, so it couldn't be read back); `secs` may be
/// anything, it never overflows. Stricter than [`iso_seconds`], which reads what it can for sorting:
/// a time cut short, seconds that aren't digits or anything after the zone is `None` here, not
/// written back as a clean-looking time.
pub fn shift_iso(iso: &str, secs: i64) -> Option<String> {
    let iso = iso.trim();
    let tail = iso.get(tail_start(iso)?..)?;
    let base = iso_seconds(iso)?;
    // reject impossible dates that the arithmetic silently rolls over (2026-02-30)
    if civil(base).get(..10) != iso.get(..10) {
        return None;
    }
    let t = base.checked_add(secs)?;
    let (first, last) = (iso_seconds("0000-01-01T00:00:00")?, iso_seconds("9999-12-31T23:59:59")?);
    if !(first..=last).contains(&t) {
        return None;
    }
    Some(format!("{}{tail}", civil(t)))
}

/// Where the part of an ISO time that [`shift_iso`] keeps as it was (fraction, zone) starts, or
/// `None` unless `iso` is a date alone (`2026-01-01`) or a date and `HH:MM`, optional `:SS` with
/// an optional fraction (`.5`), and an optional zone (`Z`, `+02:00`, `-0500`, `+02`), and nothing after.
fn tail_start(iso: &str) -> Option<usize> {
    let b = iso.as_bytes();
    let digits = |x: &[u8]| !x.is_empty() && x.iter().all(u8::is_ascii_digit);
    let digits_at = |a: usize, z: usize| b.get(a..z).is_some_and(digits);
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(digits_at(0, 4) && at(4, b'-') && digits_at(5, 7) && at(7, b'-') && digits_at(8, 10)) {
        return None;
    }
    if b.len() == 10 {
        return Some(10);
    }
    if !((at(10, b'T') || at(10, b' ')) && digits_at(11, 13) && at(13, b':') && digits_at(14, 16)) {
        return None;
    }
    // the seconds are optional (`10:00+02:00`): without them the tail starts right after the minutes
    let start = if !at(16, b':') {
        16
    } else if digits_at(17, 19) {
        19
    } else {
        return None;
    };
    let mut zone = b.get(start..)?;
    // a fraction only after the seconds: `10:00.5` is half a minute, not half a second
    if let ([b'.', rest @ ..], 19) = (zone, start) {
        let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        zone = rest.get(n..)?;
        if n == 0 {
            return None;
        }
    }
    let ok = match zone {
        [] | [b'Z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => digits(&[*h1, *h2, *m1, *m2]),
        [b'+' | b'-', hm @ ..] => matches!(hm.len(), 2 | 4) && digits(hm),
        _ => false,
    };
    ok.then_some(start)
}

/// Normalize user input to `YYYY-MM-DDTHH:MM:SS` (accepts a space instead of `T`, missing
/// seconds or time). `None` if it isn't a valid date.
pub fn normalize_iso(s: &str) -> Option<String> {
    let t = iso_seconds(s)?;
    let out = civil(t);
    // reject impossible dates that the arithmetic silently rolls over (2026-02-30)
    if out.get(..10) != s.trim().get(..10) {
        return None;
    }
    Some(out)
}

/// Granularity of the grid's date headers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupBy {
    /// Day headers, or months/years when the thumbnails are small (decided by the UI). Where it
    /// shows days, neighbouring days of one or two photos in the same month fold into one header
    /// (see [`date_runs_of`]); busy days keep their own.
    #[default]
    Auto,
    None,
    Day,
    Month,
    Year,
    /// The folder on disk each photo is in, whatever the sort: a folder's photos stand together
    /// ([`Catalog::gather_folders`]) under one header with the folder's name.
    Folder,
}

impl GroupBy {
    pub fn parse(s: &str) -> Option<GroupBy> {
        Some(match s.to_ascii_lowercase().as_str() {
            "auto" => GroupBy::Auto,
            "none" | "off" => GroupBy::None,
            "day" => GroupBy::Day,
            "month" => GroupBy::Month,
            "year" => GroupBy::Year,
            "folder" => GroupBy::Folder,
            _ => return None,
        })
    }
    /// Length of the ISO prefix that identifies a group.
    fn prefix(self) -> usize {
        match self {
            GroupBy::Year => 4,
            GroupBy::Month => 7,
            _ => 10,
        }
    }
}

/// Capture counts in chronological order, independent of how the grid is sorted.
/// A date belongs to the day at the camera, including a timestamp with an offset.
#[derive(Clone, Debug, Serialize)]
pub struct DateHistogram {
    pub by: GroupBy,
    pub counts: std::collections::BTreeMap<String, usize>,
    pub undated: usize,
}

fn capture_day(value: &str) -> Option<&str> {
    // The same shapes the catalog stores and the grid headers group by day: four year digits, a
    // time with or without seconds, and any of the zone spellings.
    // Imported RFC 3339 timestamps may use lowercase t or z. Keep their
    // camera-local day without changing what the capture-time editor accepts.
    if tail_start(value).is_none() {
        chrono::DateTime::parse_from_rfc3339(value).ok()?;
    }
    iso_seconds(value)?;
    let day = value.get(..10)?;
    // a real calendar day: `iso_seconds` lets 2023-02-29 roll over into March
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    Some(day)
}

impl DateHistogram {
    /// Include another slice of this view. The UI can split a large view across frames.
    pub fn extend(&mut self, catalog: &Catalog, ids: &[PhotoId]) {
        for &id in ids {
            let Some(photo) = catalog.photo(id) else { continue };
            let Some(key) = photo.captured.as_deref().and_then(capture_day).and_then(|d| d.get(..self.by.prefix())) else {
                self.undated += 1;
                continue;
            };
            if let Some(count) = self.counts.get_mut(key) {
                *count += 1;
            } else {
                self.counts.insert(key.to_owned(), 1);
            }
        }
    }
}

impl Catalog {
    /// Count exactly the supplied scope. Unlike date headers, equal dates form one bucket
    /// even when the photos are scattered through a name, rating or random sort.
    pub fn date_histogram(&self, ids: &[PhotoId], by: GroupBy) -> DateHistogram {
        let mut result = DateHistogram { by, counts: Default::default(), undated: 0 };
        result.extend(self, ids);
        result
    }
}

/// A run of consecutive photos with the same date (one header in the grid).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateRun {
    /// `2026-09-30` / `2026-09` / `2026`, or empty for photos without a usable date. A fold of
    /// sparse days ([`GroupBy::Auto`]) is the month (`2026-09`) when it covers all of it, else
    /// the ISO 8601 interval of its first and last day (`2026-09-01/2026-09-18`). Under
    /// [`GroupBy::Folder`] the folder's path, or empty for photos without a file.
    pub key: String,
    /// "Wednesday, 30 September 2026" / "September 2026" / "2026" / "Unknown Date" / for an
    /// interval "September 2026, 1–18". A folder's name, with the folder it is in where another
    /// run has the same name ("2026/Easter"), or "No Folder".
    pub label: String,
    /// Index of the first photo in the list.
    pub start: usize,
    pub count: usize,
}

/// Days with at most this many photos fold into their neighbours under [`GroupBy::Auto`].
const SPARSE_DAY_MAX: usize = 2;

/// A capture time for display: `2022-03-30T22:11:11` → "March 30, 2022 at 10:11:11 PM" (the
/// date alone when there is no time; the input unchanged when it doesn't parse).
pub fn display_time(iso: &str) -> String {
    let num = |r: std::ops::Range<usize>| iso.get(r).and_then(|v| v.parse::<u32>().ok());
    let (Some(y), Some(mo), Some(d)) = (num(0..4), num(5..7), num(8..10)) else { return iso.to_string() };
    let Some(month) = MONTHS.get((mo as usize).wrapping_sub(1)) else { return iso.to_string() };
    let date = format!("{month} {d}, {y}");
    match (num(11..13), num(14..16), num(17..19)) {
        (Some(h), Some(mi), s) => {
            let (h12, ampm) = match h {
                0 => (12, "AM"),
                1..=11 => (h, "AM"),
                12 => (12, "PM"),
                _ => (h - 12, "PM"),
            };
            format!("{date} at {h12}:{mi:02}:{:02} {ampm}", s.unwrap_or(0))
        }
        _ => date,
    }
}

/// Header text for a group key.
pub fn group_label(key: &str) -> String {
    let month = |k: &str| k.get(5..7).and_then(|m| m.parse::<usize>().ok()).and_then(|m| MONTHS.get(m.wrapping_sub(1)));
    // `get` rather than `[..]`: a non-ASCII key must not split a character
    let year = key.get(..4).unwrap_or(key);
    match key.len() {
        // `2026-09-01/2026-09-18`: the days of a fold that is part of a month
        21 => {
            let day = |r: std::ops::Range<usize>| key.get(r).and_then(|d| d.parse::<u32>().ok());
            match (key.get(10..11), month(key), day(8..10), day(19..21)) {
                (Some("/"), Some(m), Some(a), Some(b)) => format!("{m} {year}, {a}–{b}"),
                _ => key.to_string(),
            }
        }
        10 => match (weekday(key), month(key), key.get(8..10).and_then(|d| d.parse::<u32>().ok())) {
            (Some(w), Some(m), Some(d)) => format!("{w}, {d} {m} {year}"),
            _ => key.to_string(),
        },
        7 => month(key).map(|m| format!("{m} {year}")).unwrap_or_else(|| key.to_string()),
        4 => key.to_string(),
        _ => "Unknown Date".into(),
    }
}

impl Catalog {
    /// Split `ids` (the grid order) into runs of the same day / month / year for `key`'s date.
    /// Members of a stack share the group of the stack's first photo in the list, so a stack is
    /// never split by a header. Empty for sort keys without a date and for [`GroupBy::None`].
    /// [`GroupBy::Auto`] means days with the sparse neighbouring ones folded (see [`date_runs_of`]).
    /// [`GroupBy::Folder`] has runs for every sort key but a Custom Order.
    pub fn date_runs(&self, ids: &[PhotoId], key: SortKey, by: GroupBy) -> Vec<DateRun> {
        if !groups_by_date(key, by) || ids.is_empty() {
            return Vec::new();
        }
        date_runs_of(ids, &self.stack_index(), by, |_, id| self.date_group(id, key, by))
    }

    /// The date group of photo `id` on its own for [`Catalog::date_runs`] (`2026-09-30` /
    /// `2026-09` / `2026`; empty without a usable date): a stack's members take the group of its
    /// first photo in the list there.
    pub fn date_group(&self, id: PhotoId, key: SortKey, by: GroupBy) -> String {
        let Some(p) = self.photo(id) else { return String::new() };
        if by == GroupBy::Folder {
            return folder_path(p).unwrap_or_default();
        }
        let d = match key {
            SortKey::CaptureDate => p.captured.as_deref(),
            SortKey::ImportDate => Some(p.imported.as_str()),
            SortKey::EditDate => p.edited.as_deref(),
            _ => None,
        };
        d.filter(|d| iso_seconds(d.get(..10).unwrap_or("")).is_some()).and_then(|d| d.get(..by.prefix())).unwrap_or("").to_string()
    }
}

/// The folder photo `p` is in, spelled as its path spells it but with `/` separators and nothing
/// redundant, so photos imported through `/` and `\\` paths share it. `None` without a file.
fn folder_path(p: &crate::Photo) -> Option<String> {
    let crate::Source::File { path } = &p.source else { return None };
    let crate::query::SplitPath { prefix, mut parts, absolute } = crate::query::split_path(path, false);
    parts.pop()?;
    Some(if absolute { format!("{prefix}/{}", parts.join("/")) } else { parts.join("/") })
}

/// Name folder runs after their folders: the last name of the path, or the last two where runs of
/// different folders would read the same.
fn label_folders(runs: &mut [DateRun]) {
    let name = |key: &str| key.rsplit('/').find(|n| !n.is_empty()).unwrap_or(key).to_string();
    let mut paths: std::collections::HashMap<String, std::collections::HashSet<String>> = Default::default();
    for r in runs.iter() {
        paths.entry(name(&r.key)).or_default().insert(folder_key(&r.key));
    }
    for r in runs {
        let short = name(&r.key);
        r.label = if r.key.is_empty() {
            "No Folder".into()
        } else if paths.get(&short).is_some_and(|p| p.len() > 1) {
            crate::folders::folder_label(&r.key)
        } else {
            short
        };
    }
}

impl Catalog {
    /// `ids` with each folder's photos brought together: the folders in the order their first photo
    /// has in `ids`, the photos of a folder in the order they had. By newest capture time first, that
    /// is the folder with the newest photo first. A stack stays whole, in the folder of its highest
    /// member in `ids`; for `ids` with stacks arranged ([`Catalog::arrange_stacks`]) that is the
    /// member [`Catalog::date_runs`] goes by, so each folder has one run.
    pub fn gather_folders(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let stacks = self.stack_index();
        let mut heads: std::collections::HashMap<crate::StackId, (usize, PhotoId)> = Default::default();
        for id in ids {
            if let Some((stack, rank)) = stacks.get(id) {
                let head = heads.entry(*stack).or_insert((*rank, *id));
                if *rank < head.0 {
                    *head = (*rank, *id);
                }
            }
        }
        // each folder's place, by its identity; and by each spelling met, which spares working out the identity
        let mut places: std::collections::HashMap<String, usize> = Default::default();
        let mut spelled: std::collections::HashMap<String, usize> = Default::default();
        let mut ranked: Vec<(usize, PhotoId)> = Vec::with_capacity(ids.len());
        for &id in ids {
            let head = stacks.get(&id).and_then(|(stack, _)| heads.get(stack)).map_or(id, |head| head.1);
            let folder = self.photo(head).and_then(|p| folder_path(p)).unwrap_or_default();
            let place = *spelled.entry(folder).or_insert_with_key(|folder| {
                let next = places.len();
                *places.entry(folder_key(folder)).or_insert(next)
            });
            ranked.push((place, id));
        }
        // (stable: a folder's photos keep their order)
        ranked.sort_by_key(|(place, _)| *place);
        ranked.into_iter().map(|(_, id)| id).collect()
    }
}

/// Whether [`Catalog::date_runs`] has runs for sort key `key` grouped `by`. A Custom Order is shown
/// as it was set by hand, never regrouped.
pub fn groups_by_date(key: SortKey, by: GroupBy) -> bool {
    match by {
        GroupBy::None => false,
        GroupBy::Folder => key != SortKey::Custom,
        _ => matches!(key, SortKey::CaptureDate | SortKey::ImportDate | SortKey::EditDate),
    }
}

/// [`Catalog::date_runs`] from each photo's own group (`group(position, id)`, see
/// [`Catalog::date_group`]) and the stack index ([`Catalog::stack_index`]). Under
/// [`GroupBy::Auto`] the day runs are then folded: a stretch of two or more neighbouring runs of
/// one or two photos (a full day each) in the same month becomes one run, keyed by the month if
/// no other run has that month, else by the interval of its first and last day. A lone sparse
/// day, a day a stack splits into several runs, a busier day and the undated photos stay as
/// they are. Every photo is in exactly one run, in list order.
pub fn date_runs_of<K: AsRef<str>>(
    ids: &[PhotoId],
    stacks: &std::collections::HashMap<PhotoId, (crate::StackId, usize)>,
    by: GroupBy,
    mut group: impl FnMut(usize, PhotoId) -> K,
) -> Vec<DateRun> {
    let mut runs: Vec<DateRun> = Vec::new();
    let mut stack_key: std::collections::HashMap<crate::StackId, String> = Default::default();
    for (i, id) in ids.iter().enumerate() {
        let own;
        let k: &str = match stacks.get(id) {
            Some((sid, _)) => stack_key.entry(*sid).or_insert_with(|| group(i, *id).as_ref().to_string()),
            None => {
                own = group(i, *id);
                own.as_ref()
            }
        };
        match runs.last_mut() {
            // (one folder can be spelled two ways, `D:/` and `d:/`: the run keeps the first)
            Some(r) if r.key == k || by == GroupBy::Folder && folder_key(&r.key) == folder_key(k) => r.count += 1,
            _ => runs.push(DateRun { label: group_label(k), key: k.to_string(), start: i, count: 1 }),
        }
    }
    match by {
        GroupBy::Auto => fold_sparse_days(runs),
        GroupBy::Folder => {
            label_folders(&mut runs);
            runs
        }
        _ => runs,
    }
}

/// A day run that may fold: a full day of at most [`SPARSE_DAY_MAX`] photos, in one run only
/// (`per_day`: runs per key; a stack can split a day). Its month is the key's `YYYY-MM`.
fn sparse_month<'a>(r: &'a DateRun, per_day: &std::collections::HashMap<&str, usize>) -> Option<&'a str> {
    let sparse = r.count <= SPARSE_DAY_MAX && r.key.len() == 10 && per_day.get(r.key.as_str()) == Some(&1);
    if sparse { r.key.get(..7) } else { None }
}

/// The folds of [`date_runs_of`].
fn fold_sparse_days(runs: Vec<DateRun>) -> Vec<DateRun> {
    // how many runs each month has, to tell a whole month from a part of one
    let mut per_month: std::collections::HashMap<&str, usize> = Default::default();
    for m in runs.iter().filter_map(|r| r.key.get(..7)) {
        *per_month.entry(m).or_default() += 1;
    }
    // how many runs each day has: a day a stack split into several runs must not fold
    let mut per_day: std::collections::HashMap<&str, usize> = Default::default();
    for r in &runs {
        *per_day.entry(r.key.as_str()).or_default() += 1;
    }
    let mut out = Vec::with_capacity(runs.len());
    let mut i = 0;
    while i < runs.len() {
        let mut j = i + 1;
        let month = runs.get(i).and_then(|r| sparse_month(r, &per_day));
        if let Some(m) = month {
            while runs.get(j).and_then(|r| sparse_month(r, &per_day)) == Some(m) {
                j += 1;
            }
        }
        let stretch = runs.get(i..j).unwrap_or_default();
        let folded = month.filter(|_| stretch.len() >= 2).and_then(|m| fold(stretch, per_month.get(m) == Some(&stretch.len())));
        match folded {
            Some(run) => out.push(run),
            None => out.extend(stretch.iter().cloned()),
        }
        i = j;
    }
    out
}

/// One run for a stretch of sparse days of one month (`whole`: the stretch is all of the month's
/// runs). The interval spans the earliest and latest day in it, whatever the list's direction.
fn fold(stretch: &[DateRun], whole: bool) -> Option<DateRun> {
    let first = stretch.first()?;
    let lo = stretch.iter().map(|r| r.key.as_str()).min()?;
    let hi = stretch.iter().map(|r| r.key.as_str()).max()?;
    let key = if whole { first.key.get(..7)?.to_string() } else { format!("{lo}/{hi}") };
    Some(DateRun { label: group_label(&key), key, start: first.start, count: stretch.iter().map(|r| r.count).sum() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Op, Photo, Source};

    /// Folder runs: gathered in the order each folder first comes, whichever way the path is
    /// written, and named after the folder (with its parent only where two would read the same).
    #[test]
    fn folder_runs_gather_and_name_each_folder() {
        let mut c = Catalog::default();
        let paths = [
            Some("C:\\Photos\\2026\\Fair\\a.jpg"),
            Some("C:\\Photos\\2026\\Picnic\\b.jpg"),
            None,
            Some("C:\\Photos\\2026\\Fair\\c.jpg"),
            Some("C:\\Photos\\2025\\Picnic\\d.jpg"),
        ];
        let mut ids = Vec::new();
        for path in paths {
            let id = c.alloc_photo_id();
            let source = path.map_or(Source::Demo { scene: 1 }, |p| Source::File { path: p.into() });
            let p = Photo::new(id, source, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let shown = c.gather_folders(&ids);
        assert_eq!(shown, [ids[0], ids[3], ids[1], ids[2], ids[4]]);
        let runs = c.date_runs(&shown, SortKey::CaptureDate, GroupBy::Folder);
        let named: Vec<(&str, usize, usize)> = runs.iter().map(|r| (r.label.as_str(), r.start, r.count)).collect();
        assert_eq!(named, [("Fair", 0, 2), ("2026/Picnic", 2, 1), ("No Folder", 3, 1), ("2025/Picnic", 4, 1)]);
        assert!(c.date_runs(&shown, SortKey::Custom, GroupBy::Folder).is_empty(), "a custom order stays as arranged");
    }

    fn filed(c: &mut Catalog, path: &str) -> PhotoId {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: path.into() }, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }

    /// A folder has one header however its path is spelled.
    #[test]
    fn one_folder_spelled_two_ways_is_one_run() {
        let mut c = Catalog::default();
        let ids = [filed(&mut c, "D:/Photos/Trip/a.jpg"), filed(&mut c, "D:/Photos/Fair/b.jpg"), filed(&mut c, "d:\\Photos\\Trip\\c.jpg")];
        let shown = c.gather_folders(&ids);
        assert_eq!(shown, [ids[0], ids[2], ids[1]]);
        let runs = c.date_runs(&shown, SortKey::CaptureDate, GroupBy::Folder);
        assert_eq!(runs.iter().map(|r| (r.label.as_str(), r.count)).collect::<Vec<_>>(), [("Trip", 2), ("Fair", 1)]);
    }

    /// A stack of photos from two folders stays whole, and neither folder gets a second header for it.
    #[test]
    fn a_stack_across_folders_stays_whole_in_one_folder_run() {
        let mut c = Catalog::default();
        let a = [filed(&mut c, "/p/A/1.jpg"), filed(&mut c, "/p/A/2.jpg"), filed(&mut c, "/p/A/3.jpg")];
        let b = filed(&mut c, "/p/B/1.jpg");
        let ids = [a[0], a[1], b, a[2]];
        let op = c.group_ops(b, &[b, a[1]], false).unwrap();
        c.apply(op).unwrap();
        let stack = c.stack_of(b).unwrap().id;
        for collapsed in [false, true] {
            for op in c.set_collapsed_ops(&[stack], collapsed) {
                c.apply(op).unwrap();
            }
            let shown = c.gather_folders(&c.arrange_stacks(&ids));
            let stacked: &[PhotoId] = if collapsed { &[b] } else { &[b, a[1]] };
            assert_eq!(shown, [&[a[0], a[2]], stacked].concat(), "collapsed {collapsed}");
            let runs = c.date_runs(&shown, SortKey::CaptureDate, GroupBy::Folder);
            assert_eq!(runs.iter().map(|r| (r.label.as_str(), r.count)).collect::<Vec<_>>(), [("A", 2), ("B", stacked.len())]);
        }
    }

    #[test]
    fn calendar() {
        assert_eq!(civil(0), "1970-01-01T00:00:00");
        assert_eq!(civil(951_782_400), "2000-02-29T00:00:00");
        // A year past 9999 keeps the plain zero-padded year (no `+`), as the old `{y:04}` did.
        assert_eq!(civil(253_402_300_800), "10000-01-01T00:00:00");
        // Beyond chrono's year range the old `civil_from_days` still converted; pin that output
        // (never the epoch) in both directions and at the i64 extremes.
        assert_eq!(civil(10_000_000_000_000), "318857-05-20T17:46:40");
        assert_eq!(civil(-10_000_000_000_000), "-314918-08-13T06:13:20");
        assert_eq!(civil(i64::MAX), "292277026596-12-04T15:30:07");
        assert_eq!(civil(i64::MIN), "-292277022657-01-27T08:29:52");
        assert_eq!(weekday("2026-09-30"), Some("Wednesday"));
        assert_eq!(weekday("2026-10-01T09:00:00"), Some("Thursday"));
        assert_eq!(weekday("2000-02-29"), Some("Tuesday"));
        assert_eq!(group_label("2026-09-29"), "Tuesday, 29 September 2026");
        assert_eq!(group_label("2026-02"), "February 2026");
        assert_eq!(group_label("2026"), "2026");
        assert_eq!(group_label(""), "Unknown Date");
        // non-ASCII keys of a date's length used to be sliced mid-character
        assert_eq!(group_label("2024-01é0"), "2024-01é0");
        assert_eq!(group_label("202é01"), "January 202é01");
        assert_eq!(shift_iso("2026-12-31T23:30:00", 3600).as_deref(), Some("2027-01-01T00:30:00"));
        assert_eq!(shift_iso("2026-03-01T00:00:00.25+02:00", -1).as_deref(), Some("2026-02-28T23:59:59.25+02:00"));
        assert_eq!(shift_iso("nope", 5), None);
        // hostile shifts never overflow, and a result outside years 0000–9999 (which no ISO date
        // here can read back) is refused rather than stored
        for secs in [i64::MAX, i64::MIN, i64::MAX / 2, -(i64::MAX / 2)] {
            assert_eq!(shift_iso("2026-01-01T00:00:00", secs), None, "{secs}");
        }
        assert_eq!(shift_iso("9999-12-31T23:59:59", 1), None);
        assert_eq!(shift_iso("0000-01-01T00:00:00", -1), None);
        assert_eq!(shift_iso("9999-12-31T23:59:58", 1).as_deref(), Some("9999-12-31T23:59:59"));
        assert_eq!(normalize_iso("2026-04-01 10:05").as_deref(), Some("2026-04-01T10:05:00"));
        assert_eq!(normalize_iso("2026-02-30"), None);
    }

    #[test]
    fn a_fold_of_days_is_labelled_with_its_month_and_days() {
        assert_eq!(group_label("2026-09-01/2026-09-18"), "September 2026, 1–18");
        // an interval that doesn't read is shown as it is, never sliced mid-character
        assert_eq!(group_label("2026-13-01/2026-09-18"), "2026-13-01/2026-09-18");
        assert_eq!(group_label("2026-09-01é2026-09-1"), "2026-09-01é2026-09-1");
        assert_eq!(group_label("2026-09-0é/2026-09-1"), "2026-09-0é/2026-09-1");
    }

    #[test]
    fn shift_refuses_impossible_dates() {
        assert_eq!(shift_iso("2026-02-30T10:00:00", 60), None);
        assert_eq!(shift_iso("2026-02-29T10:00:00", 0), None);
        assert_eq!(shift_iso("2026-04-31T10:00:00", 0), None);
        assert_eq!(shift_iso("2024-02-29T10:00:00", 0).as_deref(), Some("2024-02-29T10:00:00"));
    }

    #[test]
    fn shift_keeps_the_zone_of_a_time_without_seconds() {
        assert_eq!(shift_iso("2026-01-01T10:00+02:00", 3600).as_deref(), Some("2026-01-01T11:00:00+02:00"));
        assert_eq!(shift_iso("2026-01-01T10:00Z", 60).as_deref(), Some("2026-01-01T10:01:00Z"));
        assert_eq!(shift_iso("2026-01-01T10:00", 3600).as_deref(), Some("2026-01-01T11:00:00"));
        assert_eq!(shift_iso("2026-01-01T10:00:00.5-05:00", 3600).as_deref(), Some("2026-01-01T11:00:00.5-05:00"));
        assert_eq!(iso_seconds("2026-01-01T10:00+02:00"), iso_seconds("2026-01-01T10:00"));
    }

    #[test]
    fn shift_refuses_a_time_it_cant_fully_read() {
        for bad in [
            "2026-01-01T10:0",
            "2026-01-01T10",
            "2026-01-01T",
            "2026-01-01T10:00:xx",
            "2026-01-01T10:00:0",
            "2026-01-01T10:00:00+",
            "2026-01-01T10:00:00+2",
            "2026-01-01T10:00:00+02:0",
            "2026-01-01T10:00:00.",
            "2026-01-01T10:00:00.5.5",
            "2026-01-01T10:00.5",
            "2026-01-01T10:00:00ZZ",
            "2026-01-01T10:00:00 and more",
            "2026-01-01T10:00 and more",
            "2026-01-01x10:00:00",
            "2026/01/01T10:00:00",
        ] {
            assert_eq!(shift_iso(bad, 3600), None, "{bad} doesn't fully read, so it must not be written back");
        }
        // multi-byte characters where the time, the seconds and the zone start never panic
        for at in [11, 16, 18, 21] {
            let mut s = String::from("2026-01-01T10:00:00+02:00");
            s.replace_range(at..at + 1, "é");
            assert_eq!(shift_iso(&s, 3600), None, "{s}");
            assert_eq!(shift_iso(s.get(..at + 2).unwrap(), 3600), None, "{s}");
        }
    }

    #[test]
    fn shift_keeps_a_fraction_and_zone_and_reads_back() {
        for (from, to) in [
            ("2026-01-01", "2026-01-01T01:00:00"),
            (" 2026-01-01T10:00 ", "2026-01-01T11:00:00"),
            ("2026-01-01 10:00:30", "2026-01-01T11:00:30"),
            ("2026-01-01T10:00:30.5", "2026-01-01T11:00:30.5"),
            ("2026-01-01T10:00:30Z", "2026-01-01T11:00:30Z"),
            ("2026-01-01T10:00:30+02:00", "2026-01-01T11:00:30+02:00"),
            ("2026-01-01T10:00:30-0500", "2026-01-01T11:00:30-0500"),
            ("2026-01-01T10:00:30+02", "2026-01-01T11:00:30+02"),
            ("2026-01-01T10:00:30.125+02:00", "2026-01-01T11:00:30.125+02:00"),
        ] {
            assert_eq!(shift_iso(from, 3600).as_deref(), Some(to), "{from}");
            assert_eq!(shift_iso(to, 0).as_deref(), Some(to), "{to} reads back");
        }
    }

    /// Sorting, grouping and date rules read with `iso_seconds`, which stays lenient: only the
    /// write path refuses what it can't fully read.
    #[test]
    fn reading_stays_lenient_for_sorting() {
        let at_ten = iso_seconds("2026-01-01T10:00:00");
        assert_eq!(iso_seconds("2026-01-01T10:00:00 and more"), at_ten);
        assert_eq!(iso_seconds("2026-01-01T10:00:xx"), at_ten);
        assert_eq!(iso_seconds("2026-01-01T10:0"), iso_seconds("2026-01-01"));
    }

    #[test]
    fn impossible_times_are_rejected_not_rolled_over() {
        for bad in ["2026-04-01T10:75:00", "2026-04-01 10:00:75", "2026-04-01T10:60", "2026-04-01T24:00:00", "2026-04-01T10:59:60"] {
            assert_eq!(normalize_iso(bad), None, "{bad}");
            assert_eq!(shift_iso(bad, 5), None, "{bad}");
        }
        assert_eq!(normalize_iso("2026-04-01T23:59:59").as_deref(), Some("2026-04-01T23:59:59"));
    }

    #[test]
    fn runs_by_day_month_year_keep_stacks_together() {
        let mut c = Catalog::new();
        let times = ["2026-09-30T18:00:00", "2026-09-30T09:00:00", "2026-09-29T23:59:00", "2026-08-01T10:00:00", "2025-12-31T10:00:00", ""];
        let mut ids = Vec::new();
        for t in times {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
            p.captured = (!t.is_empty()).then(|| t.to_string());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let shape = |r: &[DateRun]| r.iter().map(|r| (r.key.clone(), r.start, r.count)).collect::<Vec<_>>();
        let day = c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Day);
        // the undated photo is grouped under Unknown Date
        assert_eq!(
            shape(&day),
            vec![
                ("2026-09-30".into(), 0, 2),
                ("2026-09-29".into(), 2, 1),
                ("2026-08-01".into(), 3, 1),
                ("2025-12-31".into(), 4, 1),
                (String::new(), 5, 1)
            ]
        );
        assert_eq!(day[0].label, "Wednesday, 30 September 2026");
        assert_eq!(day[4].label, "Unknown Date");
        // Auto is days with the sparse neighbours of a month folded: here all of September
        assert_eq!(
            shape(&c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Auto)),
            vec![("2026-09".into(), 0, 3), ("2026-08-01".into(), 3, 1), ("2025-12-31".into(), 4, 1), (String::new(), 5, 1)]
        );
        assert_eq!(
            shape(&c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Month)),
            vec![("2026-09".into(), 0, 3), ("2026-08".into(), 3, 1), ("2025-12".into(), 4, 1), (String::new(), 5, 1)]
        );
        assert_eq!(
            shape(&c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Year)),
            vec![("2026".into(), 0, 4), ("2025".into(), 4, 1), (String::new(), 5, 1)]
        );
        assert!(c.date_runs(&ids, SortKey::FileName, GroupBy::Day).is_empty());
        assert!(c.date_runs(&ids, SortKey::CaptureDate, GroupBy::None).is_empty());
        // edit date: unedited photos have no date
        let r = c.date_runs(&ids, SortKey::EditDate, GroupBy::Day);
        assert_eq!(shape(&r), vec![(String::new(), 0, 6)]);
        assert_eq!(r[0].label, "Unknown Date");
        // a stack spanning midnight stays in its first member's group
        let op = c.group_ops(ids[1], &[ids[1], ids[2]], false).unwrap();
        c.apply(op).unwrap();
        let arranged = c.arrange_stacks(&ids[..5]);
        assert_eq!(
            shape(&c.date_runs(&arranged, SortKey::CaptureDate, GroupBy::Day))[..2],
            [("2026-09-30".into(), 0, 3), ("2026-08-01".into(), 3, 1)]
        );
    }

    /// A stack can put one day into several runs; such a day stays as it is under Auto.
    #[test]
    fn a_day_split_by_a_stack_does_not_fold() {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for t in ["2026-09-18T10:00:00", "2026-09-18T11:00:00", "2026-09-18T12:00:00", "2026-09-10T10:00:00", "2026-09-10T11:00:00"] {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
            p.captured = Some(t.to_string());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let [a18, c18, d18, b10, e10] = [ids[0], ids[1], ids[2], ids[3], ids[4]];
        // B10 heads an expanded stack with A18, so A18 takes the 10th: runs 10 x2, 18 x2, 10 x1
        let op = c.group_ops(b10, &[b10, a18], false).unwrap();
        c.apply(op).unwrap();
        let shown = [b10, a18, c18, d18, e10];
        let shape = |r: &[DateRun]| r.iter().map(|r| (r.key.clone(), r.count)).collect::<Vec<_>>();
        let day = c.date_runs(&shown, SortKey::CaptureDate, GroupBy::Day);
        assert_eq!(shape(&day), vec![("2026-09-10".into(), 2), ("2026-09-18".into(), 2), ("2026-09-10".into(), 1)]);
        assert_eq!(c.date_runs(&shown, SortKey::CaptureDate, GroupBy::Auto), day);
    }

    /// Under Auto, neighbouring sparse days of one month share a header, in either direction of
    /// the list; every other grouping stays one header per day.
    #[test]
    fn auto_folds_neighbouring_sparse_days_of_a_month() {
        // (day, photos that day), in list order
        let days: [(&str, usize); 9] = [
            ("2026-09-18", 1),
            ("2026-09-17", 2),
            ("2026-09-10", 3),
            ("2026-09-05", 1),
            ("2026-09-01", 1),
            ("2026-08-20", 1),
            ("2026-07-03", 1),
            ("2026-07-02", 1),
            ("", 1),
        ];
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (day, n) in days {
            for k in 0..n {
                let id = c.alloc_photo_id();
                let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
                p.captured = (!day.is_empty()).then(|| format!("{day}T{:02}:00:00", 10 + k));
                c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
                ids.push(id);
            }
        }
        let keys = |r: &[DateRun]| r.iter().map(|r| (r.key.as_str().to_string(), r.count)).collect::<Vec<_>>();
        let key_count = |k: &str, n: usize| (k.to_string(), n);
        let covers_in_order = |r: &[DateRun], total: usize| {
            let mut next = 0;
            for run in r {
                assert_eq!(run.start, next, "{run:?}");
                next += run.count;
            }
            assert_eq!(next, total);
        };
        let forward = c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Auto);
        assert_eq!(
            keys(&forward),
            vec![
                key_count("2026-09-17/2026-09-18", 3),
                key_count("2026-09-10", 3),
                key_count("2026-09-01/2026-09-05", 2),
                key_count("2026-08-20", 1),
                key_count("2026-07", 2),
                key_count("", 1),
            ]
        );
        assert_eq!(forward[0].label, "September 2026, 17–18");
        assert_eq!(forward[4].label, "July 2026");
        assert_eq!(forward[3].label, "Thursday, 20 August 2026");
        covers_in_order(&forward, ids.len());

        let reversed_ids: Vec<_> = ids.iter().rev().copied().collect();
        let backward = c.date_runs(&reversed_ids, SortKey::CaptureDate, GroupBy::Auto);
        let mut expected = keys(&forward);
        expected.reverse();
        assert_eq!(keys(&backward), expected, "the same headings in the other direction");
        covers_in_order(&backward, ids.len());
        // the month is split by a busy day, so neither half claims the whole month
        assert!(forward.iter().chain(&backward).all(|r| r.key != "2026-09"));

        // explicit grouping never folds
        let day = c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Day);
        assert_eq!(day.len(), days.len());
        assert!(day.iter().all(|r| r.key.len() == 10 || r.key.is_empty()));
        covers_in_order(&day, ids.len());
    }
}
