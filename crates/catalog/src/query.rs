//! Filtering, search and sorting.

use std::cmp::Ordering::Equal;

use serde::{Deserialize, Serialize};

use crate::{AlbumId, Catalog, ColorLabel, Flag, MediaKind, Photo, PhotoId};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RatingOp {
    #[default]
    AtLeast,
    Exactly,
    AtMost,
}

/// What the grid shows. Empty/None fields don't filter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Filter {
    /// Free-text search: every token must match filename, title, caption, keywords or synonyms, camera, lens, film stock,
    /// film camera, film lens,
    /// location or format. Tokens like `rating:3`, `rating:>=3`, `flag:pick`, `iso:>800`, `camera:x2` are fielded.
    /// `keyword:travel` includes the named keyword and its descendants. `-keyword:travel` excludes them.
    pub text: String,
    pub rating: u8,
    pub rating_op: RatingOp,
    pub flag: Option<Flag>,
    pub label: Option<ColorLabel>,
    /// Only these photos (Find Similar results…); empty = no constraint.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<PhotoId>,
    /// Show nothing: an explicit empty result (Find Similar with no matches), since an empty
    /// `only` means "no constraint".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub only_none: bool,
    /// Any of these labels (the filter bar's multi-select); empty = no constraint.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<ColorLabel>,
    /// The photos without a colour label, as one more choice of the `labels` multi-select (the
    /// filter bar's No label button): a photo passes with one of `labels` or with no label.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unlabeled: bool,
    /// Any of these flags (the filter bar's multi-select: Picked and Unflagged hide only the
    /// rejects); empty = no constraint.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "null_as_empty")]
    pub flags: Vec<Flag>,
    pub kind: Option<MediaKind>,
    /// Only JPEG images. This narrows the Photos kind without turning a file format into a media kind.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub jpeg_only: bool,
    pub edited: Option<bool>,
    /// Virtual copies only (`true`) or originals only (`false`); `None` = both (#5029).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_copy: Option<bool>,
    pub album: Option<AlbumId>,
    /// Show "Recently Deleted" instead of the library.
    pub deleted: bool,
    /// Capture date prefix (`2026`, `2026-04`, `2026-04-12`).
    pub date: Option<String>,
    /// A folder the library's photos were imported from: those photos and the ones imported from
    /// the folders inside it (see [`crate::folders`]). Photos only browsed in Local are never part
    /// of it, unlike [`Filter::folder`].
    pub library_folder: Option<String>,
    /// A keyword; hierarchical keywords match their children too (`travel` finds `travel|italy`).
    pub keyword: Option<String>,
    /// Only photos without a value for this field (one of [`crate::rules::MISSING_FIELDS`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    /// A person: photos with a named face region of this name (case-insensitive), as read from XMP.
    pub person: Option<String>,
    pub camera: Option<String>,
    /// Lens (case-insensitive substring).
    pub lens: Option<String>,
    /// Film stock, film camera and film lens (case-insensitive substrings of the photo's film notes).
    pub film_stock: Option<String>,
    pub film_camera: Option<String>,
    pub film_lens: Option<String>,
    /// Capture date range, inclusive: `dateFrom` is compared as a lower bound (`2026-04-01`),
    /// `dateTo` as a prefix upper bound (`2026-04` includes all of April).
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    /// Import date prefix.
    pub imported: Option<String>,
    /// Imported at or after this time (ISO; Recently Added).
    pub imported_from: Option<String>,
    /// Photo Merge results: `hdr`, `panorama`, `hdrPanorama` or `any` (see [`merged_kind`]).
    pub merged: Option<String>,
    /// A folder on disk: its files only (browsed ones too); `subfolders` includes everything below.
    pub folder: Option<String>,
    pub subfolders: bool,
    /// Smart-album rules (all / any / none, nested groups; see [`crate::rules`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_set: Option<crate::RuleSet>,
}

/// A list that may be given as `null`, read as empty: agents clear `flags` the way they clear `flag`.
fn null_as_empty<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortKey {
    #[default]
    CaptureDate,
    ImportDate,
    EditDate,
    FileName,
    Rating,
    /// Picks first in descending order, rejects first in ascending order.
    Flag,
    FileSize,
    /// A shuffle fixed by [`Sort::seed`]: the same seed always gives the same order, and photos
    /// added or edited later never reshuffle the others. Pick a new seed to reshuffle.
    Random,
    /// Custom Order: the order set by hand in a regular album ([`Catalog::album_photo_order`]).
    /// Anywhere else (no album, a smart album) it sorts by capture date.
    Custom,
    /// When the photo moved to Recently Deleted ([`Photo::deleted_at`]). One without a date counts as
    /// older than every dated one; ties go by capture date.
    DeleteDate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub key: SortKey,
    pub ascending: bool,
    /// Date headers in the grid (date sort keys only).
    pub group: crate::GroupBy,
    /// Which shuffle [`SortKey::Random`] gives (ignored by the other keys).
    pub seed: u64,
}

impl Sort {
    /// Which of two photos comes first in this order (never `Equal` for two photos: the id decides last).
    pub fn order(&self, a: &Photo, b: &Photo) -> std::cmp::Ordering {
        let o = match self.key {
            // `Custom` only reaches here outside a Custom Order (see [`Catalog::query_keeping`]): capture date
            SortKey::CaptureDate | SortKey::Custom => a.captured.cmp(&b.captured).then_with(|| a.imported.cmp(&b.imported)),
            SortKey::ImportDate => a.imported.cmp(&b.imported),
            SortKey::DeleteDate => {
                a.deleted_at.cmp(&b.deleted_at).then_with(|| a.captured.cmp(&b.captured)).then_with(|| a.imported.cmp(&b.imported))
            }
            SortKey::EditDate => a.edited.cmp(&b.edited),
            SortKey::FileName => cmp_name(&a.file_name, &b.file_name),
            SortKey::Rating => a.rating.cmp(&b.rating),
            SortKey::Flag => flag_rank(a.flag).cmp(&flag_rank(b.flag)),
            SortKey::FileSize => a.file_size.cmp(&b.file_size),
            SortKey::Random => shuffle_rank(self.seed, a.id).cmp(&shuffle_rank(self.seed, b.id)),
        }
        // Ties (one import batch, a burst within a second, equal ratings) sort by file name, the
        // order cameras number frames, so the order doesn't depend on how ids were allocated;
        // the id only keeps it stable.
        .then_with(|| if self.key == SortKey::FileName { Equal } else { cmp_name(&a.file_name, &b.file_name) })
        .then(a.id.cmp(&b.id));
        if self.ascending { o } else { o.reverse() }
    }
}

fn flag_rank(flag: Flag) -> u8 {
    match flag {
        Flag::Reject => 0,
        Flag::None => 1,
        Flag::Pick => 2,
    }
}

impl Default for Sort {
    fn default() -> Self {
        Sort { key: SortKey::CaptureDate, ascending: false, group: crate::GroupBy::Auto, seed: 0 }
    }
}

/// splitmix64 finaliser: a stateless, platform-independent mix (no RNG state, no `rand` version
/// to drift), so a seed names the same shuffle on every machine.
pub fn mix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A photo's place in the shuffle for `seed`.
fn shuffle_rank(seed: u64, id: PhotoId) -> u64 {
    mix64(mix64(seed) ^ id.0)
}

/// What [`Filter::prepare`] works out once for a pass over many photos.
pub(crate) struct Prepared {
    root: Option<String>,
    only: Option<std::collections::HashSet<PhotoId>>,
    /// The search words ([`Filter::tokens`]).
    tokens: Vec<String>,
    /// [`Filter::lens`] lower-cased, once per pass rather than once per photo.
    lens: Option<String>,
    /// [`Filter::film_stock`], [`Filter::film_camera`] and [`Filter::film_lens`] lower-cased, once per pass.
    film: [Option<String>; 3],
    /// A pass over the library, which makes the text kept for each photo when it isn't ([`Catalog::search_text`]).
    whole: bool,
    /// [`Filter::rule_set`] with its rules in the order to test them ([`crate::RuleSet::by_cost`]);
    /// `None` tests them as written.
    rules: Option<crate::RuleSet>,
}

/// The tokens of a search text: split at whitespace, except inside double quotes, so
/// `person:"Jane Doe"` is one token (issue #1449). An unclosed quote runs to the end of the text; a
/// backslash is an ordinary character. One pass over the text, nothing allocated.
fn search_tokens(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let mut quoted = false;
        let end = rest
            .char_indices()
            .find(|&(_, c)| {
                quoted ^= c == '"';
                !quoted && c.is_whitespace()
            })
            .map_or(rest.len(), |(i, _)| i);
        let (tok, tail) = rest.split_at(end);
        rest = tail;
        Some(tok)
    })
}

/// Whether a search text has a film token (`film:`, `filmstock:`, `filmcamera:` or `filmlens:`), which this build reads as a
/// film constraint. A quoted phrase is literal text, as in [`token_matches`].
pub(crate) fn has_film_token(text: &str) -> bool {
    search_tokens(text)
        .filter(|t| !t.starts_with('"'))
        .filter_map(|t| t.split_once(':'))
        .any(|(field, _)| ["film", "filmstock", "filmcamera", "filmlens"].contains(&field.to_lowercase().as_str()))
}

/// `s` without the double quotes around it (a missing closing quote is allowed).
fn unquote(s: &str) -> &str {
    s.strip_prefix('"').map_or(s, |inner| inner.strip_suffix('"').unwrap_or(inner))
}

/// `hay.to_lowercase().contains(needle)` for a lower-cased `needle`, without allocating when both are
/// ASCII: ASCII lower-cases byte for byte, so a window of `hay` matches when it equals `needle`
/// ignoring ASCII case. Other text goes through the Unicode tables (a letter's case can change its
/// length, and some non-ASCII letters fold to ASCII, such as the Kelvin sign to `k`).
pub(crate) fn contains_lowered(hay: &str, needle: &str) -> bool {
    if hay.is_ascii() && needle.is_ascii() {
        let (h, n) = (hay.as_bytes(), needle.as_bytes());
        return n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(needle)
}

/// Whether the word `t` (lower-cased) is in `p`, as a field of it or as plain text.
fn token_matches(p: &Photo, t: &str, hay: &Hay) -> bool {
    // a token that starts with a quote is a phrase, even with a colon in it
    if let Some((field, quoted)) = t.split_once(':').filter(|_| !t.starts_with('"')) {
        let val = unquote(quoted);
        // `>=` / `<=` before `>` / `<`: otherwise `rating:>=3` reads `=3` as the number and matches nothing
        let num = |s: &str| -> Option<(&str, f64)> {
            let op = [">=", "<=", ">", "<", "="].into_iter().find(|op| s.starts_with(op)).unwrap_or("");
            s.get(op.len()..)?.parse().ok().map(|v| (op, v))
        };
        let cmp = |x: f64, s: &str| match num(s) {
            Some((">", v)) => x > v,
            Some(("<", v)) => x < v,
            Some((">=", v)) => x >= v,
            Some(("<=", v)) => x <= v,
            Some((_, v)) => (x - v).abs() < 1e-9,
            None => false,
        };
        // Fields stored as `f32` compare at f32 precision: 2.8f32 widened to f64 is not 2.8.
        let cmp32 = |x: f32, s: &str| match num(s) {
            Some((">", v)) => x > v as f32,
            Some(("<", v)) => x < v as f32,
            Some((">=", v)) => x >= v as f32,
            Some(("<=", v)) => x <= v as f32,
            Some((_, v)) => x == v as f32,
            None => false,
        };
        return match field {
            "rating" | "stars" => cmp(p.rating as f64, val),
            "flag" => Flag::parse(val) == Some(p.flag),
            "label" | "color" => p.label.is_some_and(|l| format!("{l:?}").eq_ignore_ascii_case(val)),
            "iso" => p.meta.iso.is_some_and(|i| cmp(i as f64, val)),
            "f" | "aperture" => p.meta.aperture.is_some_and(|a| cmp32(a, val)),
            "focal" => p.meta.focal_mm.is_some_and(|a| cmp32(a, val)),
            "camera" => contains_lowered(&p.meta.camera, val),
            "lens" => contains_lowered(&p.meta.lens, val),
            "film" | "filmstock" => contains_lowered(&p.meta.film_stock, val),
            "filmcamera" => contains_lowered(&p.meta.film_camera, val),
            "filmlens" => contains_lowered(&p.meta.film_lens, val),
            "keyword" | "kw" | "-keyword" | "-kw" => {
                // While typing a name, an empty exclusion must not match the entire library.
                !val.trim().is_empty() && hay.keyword(val, quoted.starts_with('"')) != field.starts_with('-')
            }
            "person" | "who" => has_person(p, val),
            "type" | "kind" => format!("{:?}", p.kind).eq_ignore_ascii_case(val),
            "edited" => (val == "true" || val == "yes") == p.is_edited(),
            "date" => p.captured.as_deref().is_some_and(|c| c.get(..val.len()).is_some_and(|h| h.eq_ignore_ascii_case(val))),
            "copy" | "virtual" => (val == "true" || val == "yes") == p.copy_of.is_some(),
            "name" | "file" => contains_lowered(&p.file_name, val),
            // Not a known field: the colon is part of a plain word ("10:30", "Re:"), its value unquoted
            // (`re:"a b"` is the text `re:a b`).
            _ if val.len() != quoted.len() => hay.contains(&format!("{field}:{val}")),
            _ => hay.contains(t),
        };
    }
    hay.contains(unquote(t))
}

/// A photo's lower-cased text for the free-text search: the one the catalog keeps when `p` is its
/// own photo and a pass over the library made them ([`Prepared::whole`]), else made when first asked.
struct Hay<'a> {
    p: &'a Photo,
    cat: &'a Catalog,
    whole: bool,
    kept: std::cell::OnceCell<Option<&'a crate::index::PhotoText>>,
    own: std::cell::OnceCell<crate::index::PhotoText>,
}

impl Hay<'_> {
    fn text(&self) -> &crate::index::PhotoText {
        match self.kept.get_or_init(|| self.cat.search_text(self.p, self.whole)) {
            Some(t) => t,
            None => self.own.get_or_init(|| crate::index::PhotoText::of(self.p)),
        }
    }

    fn keyword(&self, value: &str, quoted: bool) -> bool {
        self.p.meta.keywords.iter().any(|k| crate::keywords::is_under(k, value))
            || (!value.is_empty()
                && self.cat.matches_synonym(&self.p.meta.keywords, |s| {
                    // In keyword:Zebra Crossing the second word is a separate
                    // text token. Quotes ask for the entire synonym as a phrase.
                    crate::keywords::same(s, value) || (!quoted && s.split_whitespace().any(|w| crate::keywords::same(w, value)))
                }))
    }

    /// Whether `t` (lower-cased) is in one field of the photo ([`crate::index::PhotoText::contains`]): a word with NUL
    /// is read from the fields themselves, for the joined text separates them with NUL.
    fn contains(&self, t: &str) -> bool {
        let direct = if t.contains('\0') { crate::index::PhotoText::field_contains(self.p, t) } else { self.text().contains(t) };
        direct || self.cat.matches_synonym(&self.p.meta.keywords, |s| contains_lowered(s, t))
    }
}

/// Whether `p` has a named face region called `name` (case-insensitive).
fn has_person(p: &Photo, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    p.people().iter().any(|n| n.to_lowercase() == name)
}

impl Filter {
    /// Constraints outside the editable rule group. Replacing rules releases a deleted
    /// source album, so the preview must release it too. The editor sends the retained
    /// kind explicitly, including on the next save after the JPEG condition is cleared.
    pub fn album_rule_scope(&self, catalog: &Catalog) -> Self {
        Self {
            library_folder: self.library_folder.clone(),
            album: self.album.filter(|id| catalog.album(*id).is_some()),
            missing: self.missing.clone(),
            jpeg_only: self.jpeg_only,
            kind: self.kind,
            ..Default::default()
        }
    }

    /// The labels that `label` and `labels` (with [`Filter::unlabeled`]) let through together (they
    /// AND), in `labels`' order; `None` when neither is set, empty when they exclude each other or
    /// only the photos without a label pass ([`Filter::unlabeled_shown`]). The chip and the filter
    /// bar's buttons show this, so they match what is filtered.
    pub fn labels_shown(&self) -> Option<Vec<ColorLabel>> {
        match (self.label, self.labels.is_empty() && !self.unlabeled) {
            (None, true) => None,
            (Some(l), true) => Some(vec![l]),
            (l, false) => Some(self.labels.iter().copied().filter(|x| l.is_none_or(|l| l == *x)).collect()),
        }
    }

    /// Whether the photos without a label are let through by the label rules: [`Filter::unlabeled`]
    /// is on and `label` (one colour) doesn't exclude them. The No label button is lit by this.
    pub fn unlabeled_shown(&self) -> bool {
        self.unlabeled && self.label.is_none()
    }

    /// Human-readable summary of the active rules (smart album tooltips, `album.list`).
    pub fn describe(&self) -> String {
        self.describe_in(None)
    }

    /// [`Filter::describe`] naming the albums its rules test (`RuleSet::describe_with`).
    pub fn describe_with(&self, cat: &crate::Catalog) -> String {
        self.describe_in(Some(cat))
    }

    /// Whether the rating rule narrows the view. Only "at least no stars" lets every photo through:
    /// "exactly" or "at most" no stars shows the unrated photos, as in Lightroom's filter bar (#3417).
    pub fn rating_filters(&self) -> bool {
        self.rating > 0 || self.rating_op != RatingOp::AtLeast
    }

    /// The flags that `flag` and `flags` let through together (they AND), in the filter bar's
    /// order; `None` when neither is set, empty when they exclude each other. The chip and the
    /// filter bar's buttons show this, so they match what is filtered.
    pub fn flags_shown(&self) -> Option<Vec<Flag>> {
        if self.flag.is_none() && self.flags.is_empty() {
            return None;
        }
        let passes = |f: &Flag| self.flag.is_none_or(|x| x == *f) && (self.flags.is_empty() || self.flags.contains(f));
        Some([Flag::Pick, Flag::Reject, Flag::None].into_iter().filter(passes).collect())
    }

    fn describe_in(&self, cat: Option<&crate::Catalog>) -> String {
        let mut v: Vec<String> = Vec::new();
        if self.rating_filters() {
            let op = match self.rating_op {
                RatingOp::AtLeast => "≥",
                RatingOp::Exactly => "=",
                RatingOp::AtMost => "≤",
            };
            v.push(format!("rating {op} {}", self.rating));
        }
        if let Some(f) = self.flag {
            v.push(format!("flag {}", format!("{f:?}").to_lowercase()));
        }
        if !self.flags.is_empty() {
            v.push(format!("flag {}", self.flags.iter().map(|f| format!("{f:?}").to_lowercase()).collect::<Vec<_>>().join(" or ")));
        }
        if let Some(l) = self.label {
            v.push(format!("label {}", format!("{l:?}").to_lowercase()));
        }
        if !self.labels.is_empty() || self.unlabeled {
            let names = self.labels.iter().map(|l| format!("{l:?}").to_lowercase()).chain(self.unlabeled.then(|| "none".to_string()));
            v.push(format!("label {}", names.collect::<Vec<_>>().join(" or ")));
        }
        if let Some(k) = self.kind {
            v.push(format!("kind {}", format!("{k:?}").to_lowercase()));
        }
        if self.jpeg_only {
            v.push("JPEG".into());
        }
        if let Some(m) = &self.merged {
            // the filter bar's Type names
            v.push(match m.as_str() {
                "hdr" => "HDR".into(),
                "panorama" => "panoramas".into(),
                "hdrPanorama" => "HDR panoramas".into(),
                "any" => "merged".into(),
                // (no such type: it matches nothing)
                other => format!("merged “{other}”"),
            });
        }
        if let Some(e) = self.edited {
            v.push(if e { "edited".into() } else { "unedited".into() });
        }
        if let Some(c) = self.virtual_copy {
            v.push(if c { "virtual copies".into() } else { "originals".into() });
        }
        if let Some(a) = self.album {
            // named as an Album rule names it
            let name = cat.and_then(|c| c.album(a)).map_or_else(|| format!("#{}", a.0), |a| format!("“{}”", a.name));
            v.push(format!("album {name}"));
        }
        for (name, val) in [
            ("keyword", &self.keyword),
            ("missing", &self.missing),
            ("person", &self.person),
            ("camera", &self.camera),
            ("lens", &self.lens),
            ("film stock", &self.film_stock),
            ("film camera", &self.film_camera),
            ("film lens", &self.film_lens),
            ("date", &self.date),
            ("folder", &self.library_folder),
            ("imported", &self.imported),
        ] {
            if let Some(x) = val {
                v.push(format!("{name} {x}"));
            }
        }
        match (&self.date_from, &self.date_to) {
            (Some(a), Some(b)) => v.push(format!("captured {a} – {b}")),
            (Some(a), None) => v.push(format!("captured from {a}")),
            (None, Some(b)) => v.push(format!("captured until {b}")),
            _ => {}
        }
        if let Some(d) = &self.imported_from {
            v.push(format!("imported from {d}"));
        }
        if !self.text.trim().is_empty() {
            v.push(format!("“{}”", self.text.trim()));
        }
        if let Some(rs) = self.rule_set.as_ref().filter(|r| !r.rules.is_empty()) {
            v.push(cat.map_or_else(|| rs.describe(), |c| rs.describe_with(c)));
        }
        if self.only_none || !self.only.is_empty() {
            v.push(format!("only {} photos", if self.only_none { 0 } else { self.only.len() }));
        }
        if v.is_empty() { "all photos".into() } else { v.join(", ") }
    }

    /// The albums this filter tests: its album field and its rules' Album rules.
    pub fn albums_tested(&self) -> Vec<crate::AlbumId> {
        let mut out: Vec<crate::AlbumId> = self.album.into_iter().collect();
        out.extend(self.rule_set.as_ref().map(crate::RuleSet::albums_tested).unwrap_or_default());
        out
    }

    /// Both the filter picker and the smart album editor can test for absent metadata.
    pub fn tests_missing_metadata(&self) -> bool {
        self.missing.is_some() || self.rule_set.as_ref().is_some_and(|r| r.reads("missing"))
    }

    /// Whether matches depend on the clock (only "in the last…" rules do).
    pub fn depends_on_now(&self) -> bool {
        self.rule_set.as_ref().is_some_and(crate::RuleSet::depends_on_now)
    }

    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        // one photo: its rules are tested as written (ordering them would cost more than it saves)
        self.matches_in(
            p,
            cat,
            &Prepared {
                root: self.library_root(),
                only: None,
                tokens: self.tokens(),
                lens: self.lens_lowered(),
                film: self.film_lowered(),
                whole: false,
                rules: None,
            },
        )
    }

    /// [`Filter::prepare`] for testing one photo at a time, with what each needs worked out once
    /// (the `only` ids are looked through, not hashed).
    pub(crate) fn prepare_one(&self, cat: &Catalog) -> Prepared {
        Prepared {
            root: self.library_root(),
            only: None,
            tokens: self.tokens(),
            lens: self.lens_lowered(),
            film: self.film_lowered(),
            whole: false,
            rules: self.ordered_rules(cat),
        }
    }

    /// The rule set to test, cheapest rule first: once per prepared filter, not per photo. `None`
    /// (as written) while any smart album tests itself or a chain is too deep ([`Catalog::keeps_written_order`]), where the
    /// order could change which photos match.
    fn ordered_rules(&self, cat: &Catalog) -> Option<crate::RuleSet> {
        if cat.keeps_written_order() {
            return None;
        }
        self.rule_set.as_ref().map(|rs| rs.by_cost(cat))
    }

    /// What [`Filter::matches_in`] needs worked out once for a pass over many photos rather than
    /// once per photo: the library folder's identity, the `only` ids as a set, the search words and the
    /// rules in the order to test them.
    pub(crate) fn prepare(&self, cat: &Catalog) -> Prepared {
        Prepared {
            root: self.library_root(),
            only: (!self.only.is_empty()).then(|| self.only.iter().copied().collect()),
            tokens: self.tokens(),
            lens: self.lens_lowered(),
            film: self.film_lowered(),
            whole: true,
            rules: self.ordered_rules(cat),
        }
    }

    /// [`Filter::lens`] lower-cased (once per pass, see [`Prepared`]).
    fn lens_lowered(&self) -> Option<String> {
        self.lens.as_deref().map(str::to_lowercase)
    }

    /// The film stock, camera and lens filters, lower-cased (once per pass, see [`Prepared`]).
    fn film_lowered(&self) -> [Option<String>; 3] {
        [&self.film_stock, &self.film_camera, &self.film_lens].map(|w| w.as_deref().map(str::to_lowercase))
    }

    /// The search words ([`search_tokens`]), lower-cased (as `str::to_lowercase` does, once per query, not once per photo).
    fn tokens(&self) -> Vec<String> {
        search_tokens(&self.text).map(str::to_lowercase).collect()
    }

    /// [`Filter::library_folder`] as a folder identity ([`folder_key`]); `None` without a choice.
    fn library_root(&self) -> Option<String> {
        // as given: a folder may be named with spaces at its edge, and trimming would make it
        // another folder
        self.library_folder.as_deref().filter(|d| !d.trim().is_empty()).map(folder_key)
    }

    /// [`Filter::matches`] with what [`Filter::prepare`] works out done already, so a query over a
    /// big library does that once, not once per photo.
    pub(crate) fn matches_in(&self, p: &Photo, cat: &Catalog, prepared: &Prepared) -> bool {
        if p.deleted != self.deleted {
            return false;
        }
        match &self.folder {
            // browsed photos only show in folder views, and in Recently Deleted once deleted (#1430)
            None if p.local && !p.deleted => return false,
            None => {}
            Some(dir) => {
                let crate::Source::File { path } = &p.source else { return false };
                if !in_folder(path, dir, self.subfolders) {
                    return false;
                }
            }
        }
        if !self.only.is_empty() && !prepared.only.as_ref().map_or_else(|| self.only.contains(&p.id), |only| only.contains(&p.id)) {
            return false;
        }
        if let Some(root) = prepared.root.as_deref()
            && !photo_in_root(p, root)
        {
            return false;
        }
        // (where the file is, what was picked by hand and what a list in the sidebar holds, a day, a keyword, a person or
        // the photos just added, is asked of the photo itself, as those lists count it; all else of the one shown for it)
        let own = p;
        let p = cat.stands_for(p);
        if self.rating_filters() {
            let ok = match self.rating_op {
                RatingOp::AtLeast => p.rating >= self.rating,
                RatingOp::Exactly => p.rating == self.rating,
                RatingOp::AtMost => p.rating <= self.rating,
            };
            if !ok {
                return false;
            }
        }
        if self.flag.is_some_and(|f| f != p.flag) || self.label.is_some_and(|l| Some(l) != p.label) || self.kind.is_some_and(|k| k != p.kind) {
            return false;
        }
        if self.jpeg_only {
            let jpeg = p.format.eq_ignore_ascii_case("jpeg") || p.format.eq_ignore_ascii_case("jpg");
            if p.kind != MediaKind::Image || !jpeg {
                return false;
            }
        }
        if self.edited.is_some_and(|e| e != p.is_edited()) {
            return false;
        }
        if self.virtual_copy.is_some_and(|c| c != p.copy_of.is_some()) {
            return false;
        }
        if let Some(rs) = &self.rule_set
            && !prepared.rules.as_ref().unwrap_or(rs).matches_shown(own, p, cat)
        {
            return false;
        }
        if (!self.labels.is_empty() || self.unlabeled) && !p.label.map_or(self.unlabeled, |l| self.labels.contains(&l)) {
            return false;
        }
        if !self.flags.is_empty() && !self.flags.contains(&p.flag) {
            return false;
        }
        if self.only_none {
            return false;
        }
        if let Some(want) = &self.merged {
            match merged_kind(&p.file_name) {
                Some(k) if want == "any" || want == k => {}
                _ => return false,
            }
        }
        if let Some(a) = self.album
            && !cat.album_contains(a, own)
        {
            return false;
        }
        if let Some(from) = &self.date_from
            && match p.captured.as_deref() {
                Some(c) => c < from.as_str(),
                None => true,
            }
        {
            return false;
        }
        if let Some(to) = &self.date_to
            && match p.captured.as_deref() {
                Some(c) => c.get(..to.len()).unwrap_or(c) > to.as_str(),
                None => true,
            }
        {
            return false;
        }
        if let Some(l) = &prepared.lens
            && !contains_lowered(&p.meta.lens, l)
        {
            return false;
        }
        for (want, have) in prepared.film.iter().zip([&p.meta.film_stock, &p.meta.film_camera, &p.meta.film_lens]) {
            if let Some(w) = want
                && !contains_lowered(have, w)
            {
                return false;
            }
        }
        if let Some(d) = &self.date
            && !own.captured.as_deref().is_some_and(|c| c.starts_with(d.as_str()))
        {
            return false;
        }
        if let Some(d) = &self.imported
            && !own.imported.starts_with(d.as_str())
        {
            return false;
        }
        if let Some(d) = &self.imported_from
            && own.imported.as_str() < d.as_str()
        {
            return false;
        }
        if let Some(key) = &self.missing
            && crate::rules::missing_value(p, key) != Some(true)
        {
            return false;
        }
        if let Some(k) = &self.keyword
            && !own.meta.keywords.iter().any(|x| crate::keywords::is_under(x, k))
        {
            return false;
        }
        if let Some(n) = &self.person
            && !has_person(own, n)
        {
            return false;
        }
        if let Some(c) = &self.camera
            && !p.meta.camera.eq_ignore_ascii_case(c)
        {
            return false;
        }
        if prepared.tokens.is_empty() {
            return true;
        }
        let hay = Hay { p, cat, whole: prepared.whole, kept: std::cell::OnceCell::new(), own: std::cell::OnceCell::new() };
        prepared.tokens.iter().all(|t| token_matches(p, t, &hay))
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: how many name comparisons were handed to the Unicode lower-casing (`cmp_name` on this thread).
    pub(crate) static CASE_FOLDED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// File name order, without allocating: letters ignore case (per-character `char::to_lowercase`) and
/// a run of digits counts as one number, so `IMG_2.jpg` comes before `IMG_10.jpg` (#4881). Numbers
/// of any length compare, as no run is parsed into an integer. Where two names differ only in
/// leading zeros (`a1`, `a01`), the one with fewer comes first.
///
/// A sort by file name compares nothing else, and a sort by a date comes to the names of the photos that tie on it (a
/// burst, one import batch), so walking two `to_lowercase` iterators was most of what sorting a big library by name
/// cost. An ASCII letter lower-cases to the one ASCII letter that `eq_ignore_ascii_case` says it is, so the names'
/// common start (bytes equal but for ASCII case) is skipped byte by byte, back to the start of a run of digits it ends
/// in (a number is compared whole); the rest is compared in ASCII lower case when it is ASCII in both names, and only
/// otherwise through the Unicode tables. The order is the same as comparing the whole names through the tables.
pub fn cmp_name(a: &str, b: &str) -> std::cmp::Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut same = ab.iter().zip(bb).take_while(|(x, y)| x.is_ascii() && x.eq_ignore_ascii_case(y)).count();
    // (the skipped bytes are ASCII, so every point in them is a character boundary)
    while same > 0 && ab.get(same - 1).is_some_and(u8::is_ascii_digit) {
        same -= 1;
    }
    let (rest_a, rest_b) = (a.get(same..).unwrap_or_default(), b.get(same..).unwrap_or_default());
    if rest_a.is_ascii() && rest_b.is_ascii() {
        let lower = |c: u8| char::from(c.to_ascii_lowercase());
        return cmp_natural(rest_a.bytes().map(lower), rest_b.bytes().map(lower));
    }
    #[cfg(test)]
    CASE_FOLDED.with(|n| n.set(n.get() + 1));
    cmp_natural(rest_a.chars().flat_map(char::to_lowercase), rest_b.chars().flat_map(char::to_lowercase))
}

/// [`cmp_name`] of two names already in lower case, character by character.
pub(crate) fn cmp_natural(x: impl Iterator<Item = char>, y: impl Iterator<Item = char>) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let mut x = x.peekable();
    let mut y = y.peekable();
    // the first difference in leading zeros, said only when the names are otherwise the same
    let mut zeros = Equal;
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return zeros,
            (None, Some(_)) => return Less,
            (Some(_), None) => return Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (by_value, by_zeros) = cmp_number(&mut x, &mut y);
                if by_value != Equal {
                    return by_value;
                }
                zeros = zeros.then(by_zeros);
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Compare the runs of ASCII digits at the front of `x` and `y` by value, consuming both: → (by
/// value, by leading zeros, fewer first).
fn cmp_number(
    x: &mut std::iter::Peekable<impl Iterator<Item = char>>,
    y: &mut std::iter::Peekable<impl Iterator<Item = char>>,
) -> (std::cmp::Ordering, std::cmp::Ordering) {
    use std::cmp::Ordering::{Equal, Greater, Less};
    fn leading_zeros(it: &mut std::iter::Peekable<impl Iterator<Item = char>>) -> usize {
        let mut n = 0;
        while it.next_if_eq(&'0').is_some() {
            n += 1;
        }
        n
    }
    let by_zeros = leading_zeros(x).cmp(&leading_zeros(y));
    // the significant digits: a longer run is the larger number; at equal length the first digit that differs decides
    let mut first_difference = Equal;
    loop {
        match (x.next_if(char::is_ascii_digit), y.next_if(char::is_ascii_digit)) {
            (Some(c), Some(d)) => first_difference = first_difference.then(c.cmp(&d)),
            (Some(_), None) => return (Greater, by_zeros),
            (None, Some(_)) => return (Less, by_zeros),
            (None, None) => return (first_difference, by_zeros),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NamePart {
    Char(char),
    Num { digits: String, zeros: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NameKey(Vec<NamePart>);

impl NameKey {
    pub(crate) fn new(s: &str) -> Self {
        let mut parts = Vec::new();
        let mut it = s.chars().flat_map(char::to_lowercase).peekable();
        while let Some(&c) = it.peek() {
            if c.is_ascii_digit() {
                let mut zeros = 0;
                while it.next_if_eq(&'0').is_some() {
                    zeros += 1;
                }
                let mut digits = String::new();
                while let Some(d) = it.next_if(char::is_ascii_digit) {
                    digits.push(d);
                }
                parts.push(NamePart::Num { digits, zeros });
            } else {
                parts.push(NamePart::Char(c));
                it.next();
            }
        }
        Self(parts)
    }

    fn first_char(&self, idx: usize) -> Option<char> {
        match self.0.get(idx)? {
            NamePart::Char(c) => Some(*c),
            NamePart::Num { zeros, digits } => {
                if *zeros > 0 {
                    Some('0')
                } else {
                    digits.chars().next()
                }
            }
        }
    }
}

impl Ord for NameKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let mut zeros_tie = Equal;
        let len = self.0.len().max(other.0.len());
        for i in 0..len {
            match (self.0.get(i), other.0.get(i)) {
                (None, None) => return zeros_tie,
                (None, Some(_)) => return Less,
                (Some(_), None) => return Greater,
                (Some(NamePart::Num { digits: da, zeros: za }), Some(NamePart::Num { digits: db, zeros: zb })) => {
                    let by_val = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
                    if by_val != Equal {
                        return by_val;
                    }
                    zeros_tie = zeros_tie.then(za.cmp(zb));
                }
                _ => {
                    let (Some(ca), Some(cb)) = (self.first_char(i), other.first_char(i)) else { continue };
                    if ca != cb {
                        return ca.cmp(&cb);
                    }
                }
            }
        }
        zeros_tie
    }
}

impl PartialOrd for NameKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Catalog {
    /// Photos matching `filter`, in `sort` order (ties broken by file name, then id).
    pub fn query(&self, filter: &Filter, sort: &Sort) -> Vec<PhotoId> {
        self.query_keeping(filter, sort, &std::collections::HashSet::new(), filter)
    }

    /// [`Catalog::query`], and with them the photos of `keep` that still match `within`, each at its place in `sort`
    /// order: a view that holds the photos it showed when an edit makes them stop matching `filter` (a smart
    /// album's rules, the filter bar), as long as they are still where the view looks (`within`: in the library,
    /// the album, the folder; not deleted).
    pub fn query_keeping(&self, filter: &Filter, sort: &Sort, keep: &std::collections::HashSet<PhotoId>, within: &Filter) -> Vec<PhotoId> {
        let prepared = filter.prepare(self);
        // `within` only decides for the few kept photos: worked out per photo, not hashed
        let within_prepared = within.prepare_one(self);
        // one pass: a folder of albums it asks about is gathered once
        let mut v: Vec<&Photo> = crate::gathering(|| {
            self.photos()
                .map(|p| p.as_ref())
                .filter(|p| filter.matches_in(p, self, &prepared) || (keep.contains(&p.id) && within.matches_in(p, self, &within_prepared)))
                .collect()
        });
        if let Some(rank) = self.custom_rank(filter, sort) {
            let at = |p: &Photo| rank.get(&p.id).copied().unwrap_or(usize::MAX);
            v.sort_by(|a, b| {
                let o = at(a).cmp(&at(b)).then(a.id.cmp(&b.id));
                if sort.ascending { o } else { o.reverse() }
            });
        } else if sort.key == SortKey::FileName {
            // `Sort::order` for `FileName` is (`cmp_name`, id), reversed when descending. Ids are
            // unique, so that order is total and descending is exactly the reverse of ascending.
            v.sort_by_cached_key(|p| (NameKey::new(&p.file_name), p.id));
            if !sort.ascending {
                v.reverse();
            }
        } else {
            v.sort_by(|a, b| sort.order(a, b));
        }
        v.into_iter().map(|p| p.id).collect()
    }

    /// Where each photo of the album sits in its Custom Order, when `sort` is [`SortKey::Custom`] and `filter`
    /// looks into a regular album; `None` for every other query (they sort by [`Sort::order`]).
    fn custom_rank(&self, filter: &Filter, sort: &Sort) -> Option<std::collections::HashMap<PhotoId, usize>> {
        let album = filter.album.filter(|a| sort.key == SortKey::Custom && self.has_custom_order(*a))?;
        Some(self.album_photo_order(album).into_iter().enumerate().map(|(i, p)| (p, i)).collect())
    }

    /// The list `was` (a [`Catalog::query`] of `filter` in `sort` order, or a [`Catalog::query_keeping`]), after ops
    /// that touched only the photos `touched` (sorted by id, each once: [`Catalog::touched_since`]): those photos
    /// taken out, and the ones that match `filter` now put back at their place in the order. With `within`, a
    /// touched photo that was in the list and still matches `within` stays, as `query_keeping` would keep it. What
    /// the query would give, without asking every photo again.
    pub fn follow(&self, was: &[PhotoId], touched: &[PhotoId], filter: &Filter, sort: &Sort, within: Option<&Filter>) -> Vec<PhotoId> {
        let listed: std::collections::HashSet<PhotoId> = was.iter().copied().filter(|id| touched.binary_search(id).is_ok()).collect();
        // a Custom Order isn't a property of each photo: the album's ranks stand in for `sort.order` (an edit that
        // changes the order itself touches no single photo, so it is never followed)
        let rank = self.custom_rank(filter, sort);
        let before = |a: &Photo, b: &Photo| match &rank {
            Some(rank) => {
                let at = |p: &Photo| rank.get(&p.id).copied().unwrap_or(usize::MAX);
                let o = at(a).cmp(&at(b)).then(a.id.cmp(&b.id));
                (if sort.ascending { o } else { o.reverse() }).is_lt()
            }
            None => sort.order(a, b).is_lt(),
        };
        let mut ids: Vec<PhotoId> = was.iter().copied().filter(|id| !listed.contains(id)).collect();
        let (prepared, within_prepared) = (filter.prepare_one(self), within.map(|w| w.prepare_one(self)));
        // one pass: a folder of albums it asks about is gathered once
        crate::gathering(|| {
            for id in touched {
                let Some(p) = self.photo(*id) else { continue };
                let kept = within.zip(within_prepared.as_ref()).is_some_and(|(w, wp)| listed.contains(id) && w.matches_in(p, self, wp));
                if filter.matches_in(p, self, &prepared) || kept {
                    // (the list is in order without the touched photos, and stays so as each is put back)
                    let at = ids.partition_point(|other| self.photo(*other).is_some_and(|o| before(o, p)));
                    ids.insert(at, *id);
                }
            }
        });
        ids
    }

    /// How many photos the grid shows for `filter`: [`Catalog::query`]'s length without its sorting, a collapsed stack
    /// counted once.
    pub fn count(&self, filter: &Filter) -> usize {
        let prepared = filter.prepare(self);
        // one pass: a folder of albums it asks about is gathered once
        let counted = |p: &Photo| filter.matches_in(p, self, &prepared);
        // (Recently Deleted shows every photo, stacked or not)
        crate::gathering(|| self.photos().filter(|p| counted(p)).count() - if filter.deleted { 0 } else { self.folded(counted) })
    }

    /// Whether the album can have a Custom Order (a regular album, not a smart album or folder).
    pub fn has_custom_order(&self, id: AlbumId) -> bool {
        self.album(id).is_some_and(|a| !a.folder && a.smart.is_none())
    }

    /// The album's photos in Custom Order: [`crate::Album::photo_order`] (members only), then the
    /// photos it doesn't list in the order they were added. Empty for smart albums and folders.
    pub fn album_photo_order(&self, id: AlbumId) -> Vec<PhotoId> {
        let Some(a) = self.album(id).filter(|_| self.has_custom_order(id)) else { return Vec::new() };
        let members: std::collections::HashSet<PhotoId> = a.photos.iter().copied().collect();
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<PhotoId> = a.photo_order.iter().copied().filter(|p| members.contains(p) && seen.insert(*p)).collect();
        out.extend(a.photos.iter().copied().filter(|p| seen.insert(*p)));
        out
    }

    /// Year → month → day counts for the "By Date" section (newest first); a collapsed stack counts once a day.
    pub fn date_groups(&self) -> Vec<DateGroup> {
        use std::collections::BTreeMap;
        // a year's photos, months and days
        type Year<'a> = (usize, BTreeMap<&'a str, usize>, BTreeMap<&'a str, usize>);
        // the first `n` characters of a date (`get`, not `[..]`: a corrupt or foreign `captured`, as a Lightroom catalog's
        // captureTime copied verbatim, may not be ASCII, and slicing it on a byte index would panic: the same rule as
        // `dates::group_label`); nothing of one without a day
        fn upto(p: &Photo, n: usize) -> Option<&str> {
            let d = p.captured.as_deref().filter(|_| p.in_library())?;
            d.get(..10).and_then(|_| d.get(..7)).and_then(|_| d.get(..4)).and_then(|_| d.get(..n))
        }
        let mut years: BTreeMap<&str, Year<'_>> = BTreeMap::new();
        for p in self.photos() {
            if let (Some(year), Some(month), Some(day)) = (upto(p, 4), upto(p, 7), upto(p, 10)) {
                let (all, months, days) = years.entry(year).or_default();
                *all += 1;
                *months.entry(month).or_default() += 1;
                *days.entry(day).or_default() += 1;
            }
        }
        // each level for itself: a stack from two days of a month is under both days and once in the month
        for n in [4, 7, 10] {
            for (d, folded) in self.folded_by(|p| upto(p, n).map(str::to_owned)) {
                let Some((all, months, days)) = d.get(..4).and_then(|year| years.get_mut(year)) else { continue };
                let count = match n {
                    4 => Some(all),
                    7 => months.get_mut(d.as_str()),
                    _ => days.get_mut(d.as_str()),
                };
                if let Some(count) = count {
                    *count -= folded;
                }
            }
        }
        let newest_first = |m: BTreeMap<&str, usize>| m.into_iter().rev().map(|(k, n)| (k.to_string(), n)).collect::<Vec<_>>();
        years
            .into_iter()
            .rev()
            .map(|(year, (count, months, days))| DateGroup { year: year.to_string(), count, months: newest_first(months), days: newest_first(days) })
            .collect()
    }

    /// All keywords with usage counts, sorted by name.
    pub fn keywords(&self) -> Vec<(String, usize)> {
        self.keyword_index().counts().map(|(k, c)| (k.to_owned(), c)).collect()
    }

    /// The people named on faces in the library (MWG regions read from XMP): how many photos each
    /// appears in and the photo showing their largest face (for a card's picture). Most photos first,
    /// then by name. Names that differ only in case are one person, shown as first seen; a person
    /// twice in one photo counts once.
    pub fn people(&self) -> Vec<Person> {
        self.people_in(&Filter::default())
    }

    /// [`Self::people`] among the photos `filter` lets through (its `person` is ignored): what the
    /// People view offers while other filters (a date, a rating, an album…) are active, so picking
    /// a person never ends in an empty grid. Only the library's photos: a file only browsed in a
    /// folder, or a deleted photo, holds no one (a person's page looks at the library).
    pub fn people_in(&self, filter: &Filter) -> Vec<Person> {
        let filter = Filter { person: None, ..filter.clone() };
        let mut m: std::collections::HashMap<String, (Person, f64)> = Default::default();
        let prepared = filter.prepare(self);
        crate::gathering(|| {
            for p in self.photos().filter(|p| p.in_library() && filter.matches_in(p, self, &prepared)) {
                let mut seen: Vec<String> = Vec::new();
                for r in p.meta.regions.iter().filter(|r| r.kind == lightcraft_meta::RegionKind::Face) {
                    let Some(name) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
                    let key = name.to_lowercase();
                    // the face's size in pixels of the photo
                    let area = (r.rect.x1 - r.rect.x0) * (r.rect.y1 - r.rect.y0) * p.width as f64 * p.height as f64;
                    let (person, best) =
                        m.entry(key.clone()).or_insert_with(|| (Person { name: name.to_string(), count: 0, photo: p.id, face: r.rect }, area));
                    if !seen.contains(&key) {
                        person.count += 1;
                        seen.push(key);
                    }
                    if area > *best || (area == *best && p.id < person.photo) {
                        (person.photo, person.face, *best) = (p.id, r.rect, area);
                    }
                }
            }
        });
        let mut v: Vec<Person> = m.into_values().map(|(p, _)| p).collect();
        v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        v
    }
}

/// A person named on faces in the library ([`Catalog::people`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub name: String,
    /// Photos they appear in.
    pub count: usize,
    /// The photo with their largest face, and that face (normalized, in the photo's upright frame).
    pub photo: PhotoId,
    pub face: lightcraft_meta::Rect,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DateGroup {
    pub year: String,
    pub count: usize,
    /// `YYYY-MM` and counts, newest first.
    pub months: Vec<(String, usize)>,
    /// `YYYY-MM-DD` and counts, newest first.
    pub days: Vec<(String, usize)>,
}

/// Whether file `path` is directly in `dir` (or anywhere below it with `deep`). Both `/` and `\\`
/// separate.
pub fn in_folder(path: &str, dir: &str, deep: bool) -> bool {
    let dir = dir.trim_end_matches(['/', '\\']);
    let Some(rest) = path.strip_prefix(dir) else { return false };
    let Some(rest) = rest.strip_prefix(['/', '\\']) else { return false };
    !rest.is_empty() && (deep || !rest.contains(['/', '\\']))
}

/// A path read the way [`folder_key`] reads it: the part `..` can't climb above (`//server/share`,
/// `c:`; empty for `/` and relative paths), the names below it, and whether it is absolute.
pub(crate) struct SplitPath {
    pub prefix: String,
    pub parts: Vec<String>,
    pub absolute: bool,
}

/// Both separators, repeated separators (also between a server and its share), `.` and a
/// trailing separator dropped, `..` resolved lexically, a Windows verbatim prefix removed;
/// `lower_drive` lower-cases a drive letter (the identity does, a display name wants it as is).
pub(crate) fn split_path(path: &str, lower_drive: bool) -> SplitPath {
    let mut s = path.replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/").or_else(|| s.strip_prefix("//./")) {
        s = match rest.strip_prefix("UNC/") {
            Some(unc) => format!("//{unc}"),
            None => rest.to_string(),
        };
    }
    let (prefix, rest) = if let Some(unc) = s.strip_prefix("//").filter(|u| !u.is_empty() && !u.starts_with('/')) {
        let mut segs = unc.split('/').filter(|x| !x.is_empty());
        let (server, share) = (segs.next().unwrap_or(""), segs.next().unwrap_or(""));
        (format!("//{server}/{share}"), segs.collect::<Vec<_>>().join("/"))
    } else if let (true, Some(drive), Some(rest)) = (matches!(s.as_bytes(), [a, b':', ..] if a.is_ascii_alphabetic()), s.get(..2), s.get(2..)) {
        (if lower_drive { drive.to_ascii_lowercase() } else { drive.to_string() }, rest.to_string())
    } else {
        (String::new(), s.clone())
    };
    let absolute = rest.starts_with('/') || !prefix.is_empty();
    let mut parts: Vec<String> = Vec::new();
    for c in rest.split('/') {
        match c {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            c => parts.push(c.to_string()),
        }
    }
    SplitPath { prefix, parts, absolute }
}

/// A folder path's identity, for telling whether two spellings name the same folder: `/` and
/// `\\` are both separators, repeated separators, `.` and a trailing separator are dropped,
/// `..` is resolved lexically, a Windows verbatim prefix (`\\?\`) is removed and the drive
/// letter lower-cased; on Windows (case-insensitive file names) the whole path is lower-cased.
/// File names are otherwise compared as written, so on a case-insensitive disk elsewhere
/// (macOS, a Samba share) two spellings that differ in case are two folders here.
/// No file-system access: the paths compared should already be absolute.
pub fn folder_key(path: &str) -> String {
    let SplitPath { prefix, parts, absolute } = split_path(path, true);
    let key = if absolute { format!("{prefix}/{}", parts.join("/")) } else { parts.join("/") };
    if cfg!(windows) { key.to_lowercase() } else { key }
}

/// Whether `path` is folder `root` or lies somewhere inside it, however either is spelled
/// (see [`folder_key`]).
pub fn folder_within(path: &str, root: &str) -> bool {
    key_within(&folder_key(path), &folder_key(root))
}

/// The names below folder `root` that lead to `path`, as the caller spelled them (`None` when
/// `path` is not at or inside `root`; empty when it is `root`). Compared by [`folder_key`], but
/// the names keep their case, which the key lowers on Windows.
pub fn folder_rest(path: &str, root: &str) -> Option<Vec<String>> {
    if !key_within(&folder_key(path), &folder_key(root)) {
        return None;
    }
    let depth = split_path(root, false).parts.len();
    Some(split_path(path, false).parts.into_iter().skip(depth).collect())
}

/// Whether a library photo (not one only browsed in Local) lies in the folder whose
/// [`folder_key`] is `root`. A plain POSIX path (no `\`, `.`, `..`, repeated or trailing
/// separators) is its own identity, so it is read without building a key for it: the check runs
/// for every photo of the library on each refresh, and this keeps it cheap.
pub(crate) fn photo_in_root(p: &Photo, root: &str) -> bool {
    if p.local {
        return false;
    }
    let crate::Source::File { path } = &p.source else { return false };
    let plain = path.starts_with('/')
        && !path.starts_with("//")
        && !path.ends_with('/')
        && !path.contains(['\\'])
        && !path.contains("//")
        && !path.contains("/.");
    if !cfg!(windows) && plain && root.starts_with('/') && !root.starts_with("//") {
        let r = root.trim_end_matches('/');
        return path.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'));
    }
    crate::local::folder_of(p).is_some_and(|f| key_within(&f, root))
}

/// [`folder_within`] for two paths already turned into their [`folder_key`].
pub(crate) fn key_within(p: &str, r: &str) -> bool {
    // `.` or `a/..` name no folder: not "everything"
    if r.is_empty() {
        return false;
    }
    // a disk's root key ends in `/` (`c:/`, `//srv/share/`), a folder's does not: same folder
    let (p, r) = (p.trim_end_matches('/'), r.trim_end_matches('/'));
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
}

/// The kind of Photo Merge result a file is, from the name merges give it (`IMG_1-HDR.dng`,
/// `IMG_1-Pano.dng`, `IMG_1-HDR-Pano.dng` — also the names other raw editors use):
/// `hdr`, `panorama` or `hdrPanorama`.
pub fn merged_kind(file_name: &str) -> Option<&'static str> {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s).to_ascii_lowercase();
    let stem = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-' || c == ' ');
    if stem.ends_with("-hdr-pano") {
        Some("hdrPanorama")
    } else if stem.ends_with("-hdr") {
        Some("hdr")
    } else if stem.ends_with("-pano") {
        Some("panorama")
    } else {
        None
    }
}
