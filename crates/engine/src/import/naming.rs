//! Import-only tags shared by file and folder templates.
use super::Photo;
use crate::rename;
use craft_naming::NameInput;

/// The tags specific to import and examples for the picker. Serial numbers are opt-in
/// and aren't added to templates used for exports or slideshows.
pub const IMPORT_TOKENS: &[(rename::TokenHelp, &str)] = &[
    (
        rename::TokenHelp { tag: "{event}", aliases: &[], meaning: "Event name for this import. Enter {event} to keep the tag as text." },
        "Spring concert",
    ),
    (rename::TokenHelp { tag: "{keywords}", aliases: &[], meaning: "Keywords for this import" }, "Concerts, Spring"),
    (rename::TokenHelp { tag: "{camera_serial_number}", aliases: &[], meaning: "Camera body serial number" }, "00742"),
    (rename::TokenHelp { tag: "{camera_make}", aliases: &[], meaning: "Camera maker" }, "Studio"),
    (rename::TokenHelp { tag: "{lens_make}", aliases: &[], meaning: "Lens maker" }, "Optics"),
];

/// What the person typed for this import, for its own tags.
#[derive(Clone, Copy, Debug, Default)]
pub struct Entered<'a> {
    pub event: &'a str,
    /// The keywords as one text ([`entered_keywords`]).
    pub keywords: &'a str,
}

impl<'a> From<&'a str> for Entered<'a> {
    fn from(event: &'a str) -> Self {
        Entered { event, keywords: "" }
    }
}

/// The text `{keywords}` stands for: the keywords in the order typed, as the catalog cleans them, without
/// those it leaves nothing of (`|`). Empty when an import has none to name anything with.
pub fn entered_keywords(keywords: &[String]) -> String {
    keywords.iter().map(|k| lightcraft_catalog::keywords::clean(k)).filter(|k| !k.is_empty()).collect::<Vec<_>>().join(", ")
}

fn tag_name(tag: &str) -> &str {
    tag.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or_default().trim()
}

/// Whether one of the shared template engine's unknown tags is the import-only tag.
pub fn import_tag(tag: &str) -> bool {
    let name = tag_name(tag);
    IMPORT_TOKENS.iter().any(|(t, _)| tag_name(t.tag).eq_ignore_ascii_case(name))
}

pub fn uses_event(template: &str) -> bool {
    substitutes_event(template, "")
}

pub fn uses_keywords(template: &str) -> bool {
    substitutes(template, "keywords", "")
}

/// Older engines keep unknown tags exactly as typed. They produce the same
/// name when the event repeats every event tag, including its spelling.
pub fn substitutes_event(template: &str, event: &str) -> bool {
    substitutes(template, "event", event)
}

fn substitutes(template: &str, name: &str, value: &str) -> bool {
    let value = value.trim();
    rename::unknown_tokens(template).iter().any(|tag| tag_name(tag).eq_ignore_ascii_case(name) && tag != value)
}

// Each folder level is a separate template. An unmatched brace in a parent
// cannot consume the opening brace of a tag in a child.
fn levels(template: &str) -> impl Iterator<Item = &str> {
    template.split(['/', '\\']).map(str::trim).filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
}

pub fn folder_substitutes_event(template: &str, event: &str) -> bool {
    levels(template).any(|level| substitutes_event(level, event))
}

pub fn folder_substitutes_keywords(template: &str) -> bool {
    levels(template).any(uses_keywords)
}

/// Expand once, then pass the result as a single literal value to the shared name builder.
/// A brace in an event name or photo title must never introduce another token.
fn literal(template: &str, input: &NameInput, p: &Photo, seq: usize, entered: Entered) -> NameInput {
    let mut out = NameInput::new(input.file_name.clone());
    out.title = craft_naming::expand_tokens_with(template, input, seq, 1, &|name, arg, _| match (name, arg) {
        ("event", None) if !entered.event.is_empty() => Some(entered.event.to_string()),
        ("keywords", None) if !entered.keywords.is_empty() => Some(entered.keywords.to_string()),
        ("camera_serial_number", None) => Some(p.meta.serial_number.clone()),
        ("camera_make", None) => Some(p.meta.make.clone()),
        ("lens_make", None) => Some(p.meta.lens_make.clone()),
        _ => None,
    });
    out
}

/// The file name for both the import review and the transfer, with the original extension.
pub fn file_name<'a>(template: &str, p: &Photo, seq: usize, entered: impl Into<Entered<'a>>) -> String {
    let input = rename::name_input(p);
    craft_naming::expand("{title}", &literal(template, &input, p, seq, entered.into()), seq)
}

pub(super) fn folders(template: &str, p: &Photo, entered: Entered) -> Vec<String> {
    let input = rename::name_input(p);
    // Only the template supplies separators. Each expanded level goes through the shared
    // folder sanitizer, including the fallback for a level made up entirely of dots.
    levels(template).flat_map(|level| craft_naming::expand_folder("{title}", &literal(level, &input, p, 1, entered), 1)).collect()
}
