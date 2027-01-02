//! Presentation-only localization. Command ids, user names and catalog data remain unchanged.
//!
//! A language is one entry in [`language_table!`] below: its BCP-47 code, the endonym shown in the
//! Settings language row, the ISO 15924 script its text needs (which picks the CJK font fallback), and its
//! message catalog (`locales/<code>.json`, embedded at build time). Adding a language is that entry
//! plus its catalogs and the corresponding language command in `menus.rs`. Settings read the
//! locale table, while the control channel uses the command mapping.

use std::{cell::RefCell, collections::BTreeMap, sync::OnceLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The language table.
///
/// The source language comes first and alone: it is the text the UI is authored in, which every
/// other language translates. `name` is written in the language itself (an endonym, so a user who
/// cannot read the current UI language can still find their own).
macro_rules! language_table {
    ($source:ident, $source_code:literal; $( $variant:ident, $code:literal, $name:literal, $script:literal, $catalog:expr );* $(;)?) => {
        /// A UI language.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Locale {
            /// The language the UI is written in.
            #[default]
            $source,
            $($variant,)*
        }

        impl Locale {
            /// Every language, in menu order (the source language first).
            pub const ALL: &'static [Self] = &[Self::$source, $(Self::$variant,)*];

            pub const fn code(self) -> &'static str {
                match self { Self::$source => $source_code, $(Self::$variant => $code,)* }
            }

            /// The language's own name, as shown in the Settings language row.
            pub const fn name(self) -> &'static str {
                match self { Self::$source => "English", $(Self::$variant => $name,)* }
            }

            /// The ISO 15924 script this language is written in (`"Latn"`, `"Jpan"`, `"Hans"`…):
            /// the craft-fonts faces for it are the ones this language needs.
            pub const fn script(self) -> &'static str {
                match self { Self::$source => "Latn", $(Self::$variant => $script,)* }
            }

            /// The language's embedded catalog, parsed once. The source language has none: its
            /// lookups return the source text itself.
            fn catalog(self) -> &'static BTreeMap<String, String> {
                static CATALOGS: OnceLock<BTreeMap<Locale, BTreeMap<String, String>>> = OnceLock::new();
                static EMPTY: OnceLock<BTreeMap<String, String>> = OnceLock::new();
                // A malformed catalog logs and comes back empty: a broken translation degrades to
                // English text, it never takes the app down. An empty translation is a missing one.
                let parse = |catalog: Option<&'static str>| match catalog {
                    Some(json) => match serde_json::from_str::<BTreeMap<String, String>>(json) {
                        Ok(mut messages) => {
                            messages.retain(|_, text| !text.is_empty());
                            messages
                        }
                        Err(error) => {
                            log::error!("Invalid message catalog for {}: {error}", self.code());
                            BTreeMap::new()
                        }
                    },
                    None => BTreeMap::new(),
                };
                CATALOGS
                    .get_or_init(|| {
                        Locale::ALL
                            .iter()
                            .map(|language| {
                                let catalog = match *language { $(Self::$variant => Some($catalog),)* _ => None };
                                (*language, parse(catalog))
                            })
                            .collect()
                    })
                    .get(&self)
                    .unwrap_or_else(|| EMPTY.get_or_init(BTreeMap::new))
            }

            pub fn parse(code: &str) -> Option<Self> {
                match code { $source_code => Some(Self::$source), $($code => Some(Self::$variant),)* _ => None }
            }

            /// Lenient lookup: `zh`, `zh-CN`, `zh_Hans`, `en-US`, `ja_JP.UTF-8`… all reach a
            /// shipped language. A region or script the table does not ship falls back to the
            /// language itself, so a user is never left with no language at all.
            pub fn parse_tag(tag: &str) -> Option<Self> {
                let tag = tag.split(['.', '@']).next().unwrap_or(tag).replace('_', "-");
                let lower = tag.to_ascii_lowercase();
                if let Some(exact) = Self::ALL.iter().find(|language| language.code().eq_ignore_ascii_case(&lower)) {
                    return Some(*exact);
                }
                let mut parts = lower.split('-');
                let language = match parts.next()? {
                    "iw" => "he",
                    other => other,
                };
                // `zh-Hans-CN`, `zh-CN` and `zh` all name the same base language.
                let script = parts.next().and_then(|part| match part {
                    "hans" | "cn" | "sg" => Some("Hans"),
                    "hant" | "tw" | "hk" | "mo" => Some("Hant"),
                    _ => None,
                });
                Self::ALL
                    .iter()
                    .find(|candidate| {
                        let base = candidate.code().split('-').next().unwrap_or_default();
                        base == language && script.is_none_or(|script| candidate.script() == script)
                    })
                    .copied()
            }

            pub fn tr(self, source: &str) -> &str {
                tr_in(self, source)
            }
        }
    };
}

// The source language, then one entry per translation: code, endonym, ISO 15924 script, embedded
// catalog (`locales/<code>.json`).
language_table! {
    En, "en";
    ZhHans, "zh-hans", "简体中文", "Hans", include_str!("../locales/zh-hans.json");
    ZhHant, "zh-hant", "繁體中文（台灣）", "Hant", include_str!("../locales/zh-hant.json");
    Ja, "ja", "日本語", "Jpan", include_str!("../locales/ja.json");
    PtBr, "pt-br", "Português (Brasil)", "Latn", include_str!("../locales/pt-br.json");
    Es, "es", "Español", "Latn", include_str!("../locales/es.json");
    De, "de", "Deutsch", "Latn", include_str!("../locales/de.json");
    Ru, "ru", "Русский", "Cyrl", include_str!("../locales/ru.json");
    Fr, "fr", "Français", "Latn", include_str!("../locales/fr.json");
    Uk, "uk", "Українська", "Cyrl", include_str!("../locales/uk.json");
    Pl, "pl", "Polski", "Latn", include_str!("../locales/pl.json");
    Cs, "cs", "Čeština", "Latn", include_str!("../locales/cs.json");
    It, "it", "Italiano", "Latn", include_str!("../locales/it.json");
    Ka, "ka", "ქართული", "Geor", include_str!("../locales/ka.json");
    Sv, "sv", "Svenska", "Latn", include_str!("../locales/sv.json");
    Fi, "fi", "Suomi", "Latn", include_str!("../locales/fi.json");
    Id, "id", "Bahasa Indonesia", "Latn", include_str!("../locales/id.json");
    Vi, "vi", "Tiếng Việt", "Latn", include_str!("../locales/vi.json");
    He, "he", "עברית", "Hebr", include_str!("../locales/he.json");
}

impl Locale {
    /// Every language in the order the Settings row lists them: English first
    /// (the source language), then the rest by their own name with accents folded, so Čeština
    /// sits under C. Names in other scripts follow the Latin ones in code point order: Cyrillic,
    /// Georgian, then the CJK languages.
    pub fn for_picker() -> Vec<Self> {
        let mut rest: Vec<Self> = Self::ALL.iter().copied().filter(|l| *l != Self::En).collect();
        rest.sort_by_cached_key(|l| name_sort_key(l.name()));
        std::iter::once(Self::En).chain(rest).collect()
    }
}

/// `name` lowercased with the Latin accents that occur in language names folded away, so a
/// byte-wise sort reads alphabetically. Other scripts are left as they are.
fn name_sort_key(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è'..='ë' | 'ē' | 'ě' | 'ę' | 'ế' | 'ệ' => 'e',
            'ì'..='ï' | 'ī' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ő' => 'o',
            'ś' | 'š' => 's',
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

// The settings file stores the BCP-47 code (`"zh-hans"`), never the Rust variant name, so a
// language can be renamed in code without invalidating anyone's settings.
impl Serialize for Locale {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for Locale {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = String::deserialize(deserializer)?;
        Locale::parse(&code).or_else(|| Locale::parse_tag(&code)).ok_or_else(|| serde::de::Error::custom(format!("unknown language {code:?}")))
    }
}

thread_local! {
    static LOCALE: std::cell::Cell<Locale> = const { std::cell::Cell::new(Locale::En) };
    /// The host's answer for the "Auto" language ([`set_default_language`]).
    static DEFAULT_LANGUAGE: std::cell::Cell<Option<Locale>> = const { std::cell::Cell::new(None) };
}

/// Install the language the "Auto" setting resolves to when nothing is stored. Each host calls
/// this once at startup through [`locale_from_tags`]: the browser host with the browser's own
/// languages, the desktop host with the operating system's preferred languages. Must run before
/// the UI state is first constructed.
pub fn set_default_language(language: Locale) {
    DEFAULT_LANGUAGE.with(|slot| slot.set(Some(language)));
}

/// The first of `tags` (BCP-47, most preferred first, as `navigator.languages` and the system's
/// language list give them) that names a shipped language; None when none does.
pub fn locale_from_tags(tags: &[String]) -> Option<Locale> {
    tags.iter().find_map(|tag| Locale::parse_tag(tag))
}

/// The UI language "Auto" resolves to: the environment's (`LIGHTCRAFT_LANGUAGE=zh-hans`, for
/// headless runs), or the host-installed default ([`set_default_language`]: the system's languages
/// on the desktop, the browser's on the web), else English.
pub fn default_language() -> Locale {
    std::env::var("LIGHTCRAFT_LANGUAGE")
        .ok()
        .and_then(|value| Locale::parse_tag(&value))
        .or_else(|| DEFAULT_LANGUAGE.with(std::cell::Cell::get))
        .unwrap_or(Locale::En)
}

pub fn set_language(language: Locale) {
    LOCALE.with(|value| value.set(language));
}

pub fn language() -> Locale {
    LOCALE.with(std::cell::Cell::get)
}

/// Resolved UI layout direction for `locale`, honouring `CRAFT_UI_DIRECTION` (`rtl` / `ltr`)
/// when set on native targets.
pub fn ui_direction(locale: Locale) -> craft::i18n::Direction {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(override_dir) = std::env::var("CRAFT_UI_DIRECTION") {
        let trimmed = override_dir.trim();
        if trimmed.eq_ignore_ascii_case("rtl") {
            return craft::i18n::Direction::Rtl;
        }
        if trimmed.eq_ignore_ascii_case("ltr") {
            return craft::i18n::Direction::Ltr;
        }
    }
    craft::i18n::direction(locale.code())
}

/// The craft framework's own words (its dialogs' titles and buttons, menus, tooltips, table headers, common actions)
/// in LightCraft's language, for the whole window: the framework reads them from the `Host` the app gives each frame
/// (`FrameInput::host`), through craft-i18n catalogs. These are LightCraft's own catalogs, keyed by English text as
/// the framework asks for its words ([`framework_catalogs`]). One host per language, kept: a new host is a new
/// generation to the framework, which builds every view again. English has none, so its words stay the framework's
/// own as before.
pub(crate) fn framework_host(language: Locale) -> Option<std::sync::Arc<craft::host::Host>> {
    use std::sync::{Arc, Mutex, PoisonError};
    static HOSTS: Mutex<BTreeMap<Locale, Option<Arc<craft::host::Host>>>> = Mutex::new(BTreeMap::new());
    if language.catalog().is_empty() {
        return None;
    }
    let mut hosts = HOSTS.lock().unwrap_or_else(PoisonError::into_inner);
    hosts
        .entry(language)
        .or_insert_with(|| {
            let (i18n, lang) = (framework_catalogs(), framework_lang(language)?);
            let app = craft::host::AppInfo { id: "lightcraft", name: APP_NAME, version: env!("CARGO_PKG_VERSION") };
            Some(Arc::new(craft::host::Host::builder(app).i18n(Arc::clone(i18n)).lang(lang).build()))
        })
        .clone()
}

/// The host English frames get: no catalogs, so the framework's words stay its own, but it names the app, so the
/// framework's `{app}` words (Settings › AI Agents: "When LightCraft is closed") don't come out blank. Kept, as
/// [`framework_host`]'s are: a new host is a new generation.
pub(crate) fn english_host() -> std::sync::Arc<craft::host::Host> {
    static HOST: std::sync::OnceLock<std::sync::Arc<craft::host::Host>> = std::sync::OnceLock::new();
    let app = craft::host::AppInfo { id: "lightcraft", name: APP_NAME, version: env!("CARGO_PKG_VERSION") };
    std::sync::Arc::clone(HOST.get_or_init(|| std::sync::Arc::new(craft::host::Host::builder(app).build())))
}

/// The application name the framework's `{app}` words stand for.
const APP_NAME: &str = "LightCraft";

/// `language` in [`framework_catalogs`].
pub(crate) fn framework_lang(language: Locale) -> Option<craft::i18n::Lang> {
    framework_catalogs().from_code(language.code())
}

/// LightCraft's catalogs as craft-i18n catalogs, built once: a row per translated message (a `"<context>|<source>"`
/// key is a row of that context), and for a message that names the app ("About LightCraft") the same row with
/// `{app}` in its place, as the framework's words write it ("About {app}"). Rows craft-i18n would refuse (different
/// placeholders, a trailing … on one side only, control characters) are left out, so they stay English rather than
/// being logged as broken.
pub(crate) fn framework_catalogs() -> &'static std::sync::Arc<craft::i18n::I18n> {
    static CATALOGS: OnceLock<std::sync::Arc<craft::i18n::I18n>> = OnceLock::new();
    CATALOGS.get_or_init(|| {
        let offered: Vec<&str> = Locale::ALL.iter().filter(|language| !language.catalog().is_empty()).map(|language| language.code()).collect();
        let catalogs = offered
            .iter()
            .filter_map(|code| Locale::parse(code))
            .map(|language| (language.code().to_owned(), String::new(), craft_catalog(language)));
        let (i18n, problems) = craft::i18n::I18n::from_owned(catalogs.collect::<Vec<_>>(), &offered);
        for problem in problems {
            log::debug!("framework words: {problem}");
        }
        std::sync::Arc::new(i18n)
    })
}

/// One language's catalog in craft-i18n's row format: `context<TAB>source<TAB>translation`, escaped.
fn craft_catalog(language: Locale) -> String {
    fn escape(text: &str) -> String {
        text.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t")
    }
    /// `{name}` placeholders, sorted, as craft-i18n compares them.
    fn placeholders(text: &str) -> Vec<&str> {
        let mut names = Vec::new();
        let mut rest = text;
        while let Some((_, after)) = rest.split_once('{') {
            let Some((name, after)) = after.split_once('}') else { break };
            names.push(name);
            rest = after;
        }
        names.sort_unstable();
        names
    }
    let mut rows = String::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut add = |context: &str, source: &str, translation: &str| {
        let hidden = |text: &str| text.chars().any(|c| c != '\n' && c != '\t' && (c.is_control() || c == '\u{feff}'));
        let fits = !source.is_empty()
            && !translation.is_empty()
            && !context.starts_with(['@', '#'])
            && ![context, source, translation].into_iter().any(hidden)
            && placeholders(source) == placeholders(translation)
            && source.ends_with('…') == translation.ends_with('…');
        if fits && seen.insert((context.to_owned(), source.to_owned())) {
            rows.push_str(&format!("{}\t{}\t{}\n", escape(context), escape(source), escape(translation)));
        }
    };
    for (key, translation) in language.catalog() {
        // a contextual message (`tr_ctx`): its context is a plain word before the bar
        match key.split_once('|') {
            Some((context, source)) if !context.is_empty() && context.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
                add(context, source, translation);
            }
            _ => add("", key, translation),
        }
        if key.contains(APP_NAME) && translation.contains(APP_NAME) && !key.contains("{app}") {
            add("", &key.replace(APP_NAME, "{app}"), &translation.replace(APP_NAME, "{app}"));
        }
    }
    rows
}

/// Translate a built-in display label, preserving unknown labels verbatim.
/// Never call this on editable user text, filenames or command identifiers.
pub fn tr(source: &str) -> &str {
    tr_in(language(), source)
}

/// Develop presets' own wording, for a language that words them differently from the other kinds
/// of preset (export, filter, curve…) a message is shared with.
pub const DEVELOP_PRESETS_CONTEXT: &str = "develop presets";
/// The filter bar's filter presets, where "Presets" alone reads as the develop presets.
pub const FILTER_BAR_CONTEXT: &str = "filter bar";
/// The rename dialog's template presets, where "Presets" alone reads as the develop presets.
pub const RENAME_DIALOG_CONTEXT: &str = "rename dialog";
/// Every context a catalog may key an entry by ([`tr_ctx`]); the tests check each entry's message.
#[cfg(test)]
const CONTEXTS: [&str; 4] = [BOOL_CONTEXT, DEVELOP_PRESETS_CONTEXT, FILTER_BAR_CONTEXT, RENAME_DIALOG_CONTEXT];

/// [`tr`] for a message whose translation depends on where it appears: a catalog entry keyed
/// `"<context>|<source>"` wins, else the plain message. A language adds the contextual entry only
/// where its shared translation reads wrongly there (Japanese はい / いいえ as a rule's value).
pub fn tr_ctx<'a>(context: &str, source: &'a str) -> &'a str {
    tr_ctx_in(language(), context, source)
}

/// A UI command's label from the command tables, in the context its command gives it: the File
/// menu's "Export Presets…" exports develop presets, the curve panel's and the Effect menu's
/// their own kind. Wherever a command's label is shown (menus, Keyboard Shortcuts).
pub fn command_label<'a>(id: &str, label: &'a str) -> &'a str {
    match id {
        "file.exportPresets" => tr_ctx(DEVELOP_PRESETS_CONTEXT, label),
        _ => tr(label),
    }
}

fn tr_ctx_in<'a>(language: Locale, context: &str, source: &'a str) -> &'a str {
    match language.catalog().get(&format!("{context}|{source}")) {
        Some(translation) => translation.as_str(),
        None => tr_in(language, source),
    }
}

/// Catalog values are `'static` (they live in the embedded file), so a translation can be handed
/// out for as long as the `'static` key it was looked up by.
fn tr_in(language: Locale, source: &str) -> &str {
    if language.catalog().is_empty() {
        return source;
    }
    thread_local! {
        static VERBATIM: RefCell<BTreeMap<Locale, BTreeMap<String, &'static str>>> = const { RefCell::new(BTreeMap::new()) };
    }
    VERBATIM.with_borrow_mut(|cache| {
        let verbatim = cache.entry(language).or_insert_with(|| catalog_verbatim(language));
        verbatim.get(source).copied().unwrap_or(source)
    })
}

/// One language's catalog keyed for lookup, with values that outlive the catalog's own borrow.
fn catalog_verbatim(language: Locale) -> BTreeMap<String, &'static str> {
    language.catalog().iter().map(|(key, value)| (key.clone(), value.as_str())).collect()
}

/// `"s"` for a count other than one: the plural ending of English messages. Computed before a [`tr_format!`] rather
/// than inside it, since the macro repeats its arguments once per language.
pub(crate) fn plural_s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

// `tr_format!` (one arm per message, one `format!` per language) is generated by `build.rs` from
// `locales/*-formats.json`.
include!(concat!(env!("OUT_DIR"), "/tr-formats.rs"));

/// Feedback after the browser confirms a clipboard write.
pub(crate) fn copied_file_paths(count: usize) -> String {
    if count == 1 { tr("Copied one file path").to_owned() } else { tr_format!("Copied {count} file paths", count = count) }
}

/// The web build's notice for a dropped file the browser could not read.
pub fn dropped_file_unreadable(name: &str, error: &str) -> String {
    tr_format!("Could not read {name}: {e}", name = name, e = error)
}

/// The web build's notice and host error when browser storage refuses an original.
pub fn original_storage_refused(name: &str, error: &str) -> String {
    tr_format!("{name} was not added: browser storage refused it ({e}). Free up space or back up and clear old photos.", name = name, e = error)
}

/// The web build's notice for dropped files the library refused.
pub fn dropped_import_failed(error: &str) -> String {
    tr_format!("Import failed: {e}", e = error)
}

/// The web build's notice for `n` dropped photos that joined the library.
pub fn dropped_photos_added(n: usize) -> String {
    tr_format!("Added {n} photo{}", if n == 1 { "" } else { "s" }, n = n)
}

/// The web build's notice for `n` dropped photos that came back from Recently Deleted.
pub fn dropped_photos_restored(n: usize) -> String {
    tr_format!("Restored {} photo{} from Recently Deleted", n, if n == 1 { "" } else { "s" })
}

/// The web build's notice for what a drop of photos came to, from the `library.import` report: every outcome that
/// happened (added, restored from Recently Deleted, not readable), joined with " · " as the desktop import's notice
/// joins its parts, or `None` when none did (duplicates only).
pub fn dropped_photos_outcome(report: &serde_json::Value) -> Option<String> {
    let count = |k: &str| report[k].as_array().map_or(0, Vec::len);
    let parts: Vec<String> = [
        (count("imported"), dropped_photos_added as fn(usize) -> String),
        (count("restored"), dropped_photos_restored),
        (count("failed"), dropped_photos_unreadable),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, say)| say(n))
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The web build's notice for `n` dropped photos that could not be read.
pub fn dropped_photos_unreadable(n: usize) -> String {
    tr_format!("{} photo{} not readable", n, if n == 1 { "" } else { "s" })
}

/// The title and text of the message box shown when the desktop app's window can't start
/// (issue #260), in the UI language: the error and, when there is one, the log file to look in.
pub fn startup_failed_message(error: &str, log_file: Option<&str>) -> (String, String) {
    let text = match log_file {
        Some(path) => tr_format!("LightCraft could not open its window: {e}\n\nThe log file has the details: {path}", e = error, path = path),
        None => tr_format!("LightCraft could not open its window: {e}", e = error),
    };
    (tr("LightCraft could not start").to_string(), text)
}

/// The title and text of the message box shown when LightCraft stopped while its window was up
/// (issue #1337: the window's renderer after the graphics driver reset the GPU), in the UI
/// language: what happened and, when there is one, the log file to look in.
pub fn stopped_message(error: &str, log_file: Option<&str>) -> (String, String) {
    let text = match log_file {
        Some(path) => tr_format!("LightCraft stopped unexpectedly: {e}\n\nThe log file has the details: {path}", e = error, path = path),
        None => tr_format!("LightCraft stopped unexpectedly: {e}", e = error),
    };
    (tr("LightCraft stopped").to_string(), text)
}

/// Whether sentence case may upper-case `c`. Georgian has no case: upper-casing Mkhedruli would
/// turn it into Mtavruli, a different (all-caps) script, so Georgian letters stay as written.
pub fn capitalizes(c: char) -> bool {
    !matches!(c, '\u{10A0}'..='\u{10FF}' | '\u{1C90}'..='\u{1CBF}' | '\u{2D00}'..='\u{2D2F}')
}

/// `text` with its first letter upper-cased ("its input" → "Its input"), unless [`capitalizes`]
/// says that letter has no capital to take.
pub fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if capitalizes(first) => first.to_uppercase().chain(chars).collect(),
        _ => text.to_string(),
    }
}

/// A stock preset's or profile's name in the UI language; an imported or user-edited name stays
/// exactly as its owner wrote it.
pub fn builtin_label(source: &str, builtin: bool) -> &str {
    if builtin { tr(source) } else { source }
}

/// Whether profile `id` ships with the app (a measured camera look does too), so its texts can be translated.
pub fn is_builtin_profile(id: &str) -> bool {
    lightcraft_engine::presets::profile(id).is_some() || lightcraft_engine::camera_looks::find(id).is_some()
}

/// A profile's name for display: a built-in profile's is translated, an imported LUT's is shown as
/// its file named it (it may happen to match a message, like "Vivid").
pub fn profile_label<'a>(id: &str, name: &'a str) -> &'a str {
    builtin_label(name, is_builtin_profile(id))
}

/// [`profile_label`] where a profile stands apart from its group (the applied profile, favourites, recent ones): a
/// measured camera look says its camera there, since a built-in profile can have the same plain name ("Vivid").
pub fn profile_label_alone<'a>(id: &str, name: &'a str) -> std::borrow::Cow<'a, str> {
    match lightcraft_engine::camera_looks::find(id) {
        Some(look) => format!("{} ({})", tr(&look.name), look.model).into(),
        None => profile_label(id, name).into(),
    }
}

/// Why a photo shows its starting look instead of the measured look its settings name, in the UI language.
pub fn missing_look_text(missing: &lightcraft_engine::camera_looks::MissingLook) -> String {
    let name = tr(&missing.look.name);
    if missing.smart_preview {
        tr_format!(
            "The profile “{name}” needs the original file, which is offline: its smart preview was made by an older version and can't render it. Reconnect the original or choose another profile.",
            name = name
        )
    } else {
        tr_format!("The profile “{name}” can't be rendered from this file. Choose another profile.", name = name)
    }
}

/// An Activity (history) step for display. The step's stored label stays English; generated steps
/// are translated around the names they carry, and a user preset's name is kept verbatim.
pub fn history_label(source: &str, presets: &[lightcraft_develop::Preset]) -> String {
    if let Some(name) = source.strip_prefix("Preset: ") {
        // A user preset may share a stock preset's name: then the step could be either, so it
        // keeps the name as written.
        let builtin = presets.iter().any(|p| p.builtin && p.name == name) && !presets.iter().any(|p| !p.builtin && p.name == name);
        return tr_format!("Preset: {name}", name = builtin_label(name, builtin));
    }
    if let Some(name) = source.strip_prefix("Reset ") {
        return tr_format!("Reset {name}", name = tr(name));
    }
    if let Some(name) = source.strip_prefix("Quick Develop: ") {
        return tr_format!("Quick Develop: {name}", name = tr(name));
    }
    tr(source).to_string()
}

/// A library source's heading (All Photos, Recently Deleted…) in the UI language; an album's
/// name is the user's and stays verbatim.
pub fn source_label(source: lightcraft_engine::LibrarySource, catalog: &lightcraft_catalog::Catalog) -> String {
    let label = source.label(catalog);
    if matches!(source, lightcraft_engine::LibrarySource::Album(id) if catalog.album(id).is_some()) { label } else { tr(&label).to_string() }
}

/// What the grid is titled for the session's source: [`source_label`], or a library or browsed
/// folder's last two names (`photos/travel`; the folder's name is the user's and stays verbatim).
pub fn source_title(session: &lightcraft_engine::Session) -> String {
    use lightcraft_engine::LibrarySource;
    match (session.source, session.library_folder.as_deref(), session.browse.as_ref()) {
        (LibrarySource::LibraryFolder, Some(path), _) => lightcraft_catalog::folders::folder_label(path),
        (LibrarySource::Folder, _, Some(b)) if !b.path.is_empty() => lightcraft_catalog::folders::folder_label(&b.path),
        (source, _, _) => source_label(source, &session.catalog),
    }
}

/// For a smart album on a loop (it includes itself through the albums it tests, so it holds no
/// photos): what the album's empty view says, as its title and what to do about it, naming the
/// album the loop goes through. `None` for an album that is not on a loop.
pub fn album_loop_note(catalog: &lightcraft_catalog::Catalog, id: lightcraft_catalog::AlbumId) -> Option<(String, String)> {
    let through = catalog.album_loops_through(id)?;
    let body = if through == id {
        tr("It tests itself: change its rules (Edit Smart Album…)").to_string()
    } else {
        let name = catalog.album(through).map(|a| a.name.clone()).unwrap_or_default();
        tr_format!("It leads back to itself through “{}”: change the rules of one album on the loop (Edit Smart Album…)", name)
    };
    Some((tr("This album is in a loop, so it shows nothing").to_string(), body))
}

/// A date group heading (`2026-09-20`, `2026-09`, `2026`) in the UI language: the grid's full
/// form, or the date sidebar's `short` one ("Sunday, 20" / "September" / "2026"; a fold of days
/// such as `2026-09-01/2026-09-18` reads "September 2026, 1–18" in English, with the month in the
/// language's own words elsewhere). English keeps the
/// catalog's own wording; every other language formats it with its `*-formats.json` date
/// patterns and weekday names. The grouping keys themselves never change.
pub fn date_group_label(key: &str, short: bool) -> String {
    let label = lightcraft_catalog::dates::group_label(key);
    if language() == Locale::En {
        return if short {
            match key.len() {
                // "September 2026" → "September"
                7 => label.split(' ').next().unwrap_or(&label).to_string(),
                // "Sunday, 20 September 2026" → "Sunday, 20"
                10 => label.rsplitn(3, ' ').nth(2).unwrap_or(&label).to_string(),
                _ => label,
            }
        } else {
            label
        };
    }
    // a fold of sparse days of one month (`2026-09-01/2026-09-18`): the month in this language, then the days
    if key.len() == 21
        && label != key
        && let (Some(month), Some(from), Some(to)) =
            (key.get(..7), key.get(8..10).and_then(|d| d.parse::<u32>().ok()), key.get(19..21).and_then(|d| d.parse::<u32>().ok()))
    {
        let month = date_group_label(month, short);
        return tr_format!("{month}, {from}–{to}", month = month, from = from, to = to);
    }
    let Some(year) = key.get(..4).and_then(|y| y.parse::<u32>().ok()) else { return tr(&label).to_string() };
    if key.len() == 4 {
        return tr_format!("{year}", year = year);
    }
    let Some(month) = key.get(5..7).and_then(|m| m.parse::<u32>().ok()).filter(|m| (1..=12).contains(m)) else {
        return tr(&label).to_string();
    };
    if key.len() == 7 {
        return if short { tr_format!("{month}", month = month) } else { tr_format!("{month} {year}", month = month, year = year) };
    }
    if key.len() == 10
        && let Some(weekday) = lightcraft_catalog::dates::weekday(key)
        && let Some(day) = key.get(8..10).and_then(|d| d.parse::<u32>().ok())
    {
        let weekday = tr(weekday);
        return if short {
            tr_format!("{weekday}, {day}", weekday = weekday, day = day)
        } else {
            tr_format!("{weekday}, {day} {month} {year}", weekday = weekday, day = day, month = month, year = year)
        };
    }
    tr(&label).to_string()
}

/// A capture time for display in the UI language (English: "March 30, 2022 at 10:11:11 PM");
/// the metadata itself is never rewritten, and a value that doesn't parse is shown as it is.
pub fn display_time(iso: &str) -> String {
    if language() == Locale::En || lightcraft_catalog::dates::normalize_iso(iso).is_none() {
        return lightcraft_catalog::dates::display_time(iso);
    }
    let date = date_group_label(iso.get(..10).unwrap_or(iso), false);
    match iso.get(11..).filter(|time| !time.is_empty()) {
        Some(time) => format!("{date} {time}"),
        None => date,
    }
}

/// Built-in colour names are translated; custom label names are user data.
pub fn color_label(catalog: &lightcraft_catalog::Catalog, label: lightcraft_catalog::ColorLabel) -> String {
    catalog.custom_label_name(label).map_or_else(|| tr(&catalog.label_name(label)).to_string(), str::to_string)
}

/// A legacy smart-album filter summary, using the same display labels as filter chips.
pub fn filter_label(filter: &lightcraft_catalog::Filter, catalog: &lightcraft_catalog::Catalog) -> String {
    if filter.only_none {
        return tr("Only 0 photos").to_string();
    }
    if language() == Locale::En {
        filter.describe_with(catalog)
    } else {
        lightcraft_engine::filter_chips(filter, catalog)
            .iter()
            .map(|chip| crate::panels::chips::display_label(chip, filter, catalog))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// What people read for a smart-album rule's problem, under its row: the field's name and the
/// issue, in the current language ("Title: needs something to look for").
pub fn problem_text(problem: &lightcraft_catalog::rules::Problem) -> String {
    problem_text_in(language(), problem)
}

/// [`problem_text`] with the rule's position first ("#2.1 Rating: …"), for lists away from the
/// editor (the sidebar's tooltip).
pub fn problem_line(problem: &lightcraft_catalog::rules::Problem) -> String {
    problem_line_in(language(), problem)
}

fn problem_text_in(language: Locale, problem: &lightcraft_catalog::rules::Problem) -> String {
    let issue = tr_in(language, problem.issue.text());
    // Japanese and Chinese catalogs join a label and its text with a full-width colon
    let colon = if matches!(language.script(), "Jpan" | "Hans" | "Hant") { "：" } else { ": " };
    match problem.field.as_deref() {
        Some(field) => format!("{}{colon}{issue}", tr_in(language, lightcraft_catalog::rules::field_label(field).unwrap_or(field))),
        None => issue.to_string(),
    }
}

fn problem_line_in(language: Locale, problem: &lightcraft_catalog::rules::Problem) -> String {
    let at: Vec<String> = problem.path.iter().map(|i| i.saturating_add(1).to_string()).collect();
    // a problem with the album filter around the rules has no rule to point at
    if at.is_empty() {
        return problem_text_in(language, problem);
    }
    format!("#{} {}", at.join("."), problem_text_in(language, problem))
}

/// What people read for smart-album choice `id` of `field` ("Gemeinfrei" for `publicDomain` in
/// German); an id the field doesn't know, as written.
pub fn choice_text<'a>(field: &str, id: &'a str) -> &'a str {
    choice_text_in(language(), field, id)
}

fn choice_text_in<'a>(language: Locale, field: &str, id: &'a str) -> &'a str {
    lightcraft_catalog::rules::choice_label(field, id).map_or(id, |label| tr_in(language, label))
}

/// What people read for a smart-album yes/no value ("Ja" / "Nein" in German).
pub fn bool_text(b: bool) -> &'static str {
    bool_text_in(language(), b)
}

/// The context of a smart-album yes/no value ([`tr_ctx_in`]).
const BOOL_CONTEXT: &str = "smart album value";

fn bool_text_in(language: Locale, b: bool) -> &'static str {
    tr_ctx_in(language, BOOL_CONTEXT, lightcraft_catalog::rules::bool_label(b))
}

/// A rule summary for display, keeping free-text rule values verbatim.
pub fn rules_label(rules: &lightcraft_catalog::RuleSet, catalog: &lightcraft_catalog::Catalog) -> String {
    fn describe(rules: &lightcraft_catalog::RuleSet, catalog: &lightcraft_catalog::Catalog, depth: usize) -> String {
        use lightcraft_catalog::{
            Match, Rule,
            rules::{FIELDS, Kind, ops_for},
        };
        if depth >= 16 {
            return tr("Nested group").to_string();
        }
        let parts: Vec<String> = rules
            .rules
            .iter()
            .map(|rule| match rule {
                Rule::Group { group } => format!("({})", describe(group, catalog, depth + 1)),
                Rule::Field { field, op, value } => {
                    let Some((_, label, kind)) = FIELDS.iter().find(|entry| entry.0 == field) else { return field.clone() };
                    let operator = ops_for(*kind).iter().find(|entry| entry.0 == op).map_or(op.as_str(), |entry| entry.1);
                    let text = match kind {
                        // the album's name, as people know it (a user's name is never translated)
                        Kind::Album => lightcraft_catalog::rules::album_name(value, Some(catalog)),
                        Kind::Choice(_) => value.as_str().map_or_else(|| value.to_string(), |id| choice_text(field, id).to_string()),
                        Kind::Bool => lightcraft_catalog::rules::bool_value(value).map_or_else(|| value.to_string(), |b| bool_text(b).to_string()),
                        Kind::Area => lightcraft_catalog::rules::GpsArea::parse(value).map_or_else(|_| value.to_string(), |a| a.describe()),
                        Kind::Circle => lightcraft_catalog::rules::GpsCircle::parse(value).map_or_else(
                            |_| value.to_string(),
                            |c| {
                                tr_format!(
                                    "within {d} of {lat}, {lon}",
                                    d = lightcraft_catalog::rules::format_distance(c.radius),
                                    lat = c.lat,
                                    lon = c.lon
                                )
                            },
                        ),
                        _ if matches!(op.as_str(), "inLast" | "notInLast") => format!(
                            "{} {}",
                            value.get("n").unwrap_or(&serde_json::Value::Null),
                            tr(value.get("unit").and_then(serde_json::Value::as_str).unwrap_or("days"))
                        ),
                        _ => value.as_str().map(str::to_string).unwrap_or_else(|| if value.is_null() { String::new() } else { value.to_string() }),
                    };
                    format!("{} {} {text}", tr(label), tr(operator)).trim().to_string()
                }
            })
            .collect();
        let join = match rules.mode {
            Match::All => tr("and"),
            Match::Any | Match::None => tr("or"),
        };
        let text = parts.join(&format!(" {join} "));
        if rules.mode == Match::None { format!("{} ({text})", tr("none of")) } else { text }
    }
    // Preserve the established source-language summary.
    if language() == Locale::En { rules.describe_with(catalog) } else { describe(rules, catalog, 0) }
}

#[cfg(test)]
mod gaps;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod picker_order_tests {
    use super::*;

    #[test]
    fn picker_lists_english_first_then_names_alphabetically() {
        let order = Locale::for_picker();
        assert_eq!(order.first(), Some(&Locale::En));
        assert_eq!(order.len(), Locale::ALL.len());
        let keys: Vec<String> = order[1..].iter().map(|l| name_sort_key(l.name())).collect();
        assert!(keys.windows(2).all(|w| w[0] <= w[1]), "{keys:?}");
        assert_eq!(name_sort_key("Čeština"), "cestina");
    }

    #[test]
    fn language_commands_list_the_picker_order() {
        let menu: Vec<&str> = crate::menus::LANGUAGE_COMMANDS.iter().map(|c| c.1).collect();
        let picker: Vec<&str> = Locale::for_picker().into_iter().map(Locale::name).collect();
        assert_eq!(menu, picker, "the language commands and the Settings row list the languages the same way");
    }
}
