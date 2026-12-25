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
    (rename::TokenHelp { tag: "{camera_serial_number}", aliases: &[], meaning: "Camera body serial number" }, "00742"),
    (rename::TokenHelp { tag: "{camera_make}", aliases: &[], meaning: "Camera maker" }, "Studio"),
    (rename::TokenHelp { tag: "{lens_make}", aliases: &[], meaning: "Lens maker" }, "Optics"),
];

fn tag_name(tag: &str) -> &str {
    tag.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or_default().trim()
}

fn import_token(tag: &str) -> Option<&'static str> {
    let name = tag_name(tag);
    IMPORT_TOKENS.iter().find(|(t, _)| tag_name(t.tag).eq_ignore_ascii_case(name)).map(|(t, _)| t.tag)
}

/// Whether the import engine recognizes this tag in addition to the shared tokens.
pub fn import_tag(tag: &str) -> bool {
    import_token(tag).is_some()
}

/// Camera tags a receiving desktop must expand for this transfer, in canonical spelling.
pub fn camera_tags(organize: &str, rename: &str) -> Vec<&'static str> {
    let mut required = Vec::new();
    for template in levels(organize).chain([rename]) {
        for tag in rename::unknown_tokens(template) {
            if let Some(token) = import_token(&tag)
                && token != "{event}"
                && !required.contains(&token)
            {
                required.push(token);
            }
        }
    }
    required
}

pub fn uses_event(template: &str) -> bool {
    substitutes_event(template, "")
}

/// Older engines keep unknown tags exactly as typed. They produce the same
/// name when the event repeats every event tag, including its spelling.
pub fn substitutes_event(template: &str, event: &str) -> bool {
    let event = event.trim();
    rename::unknown_tokens(template).iter().any(|tag| tag_name(tag).eq_ignore_ascii_case("event") && tag != event)
}

// Each folder level is a separate template. An unmatched brace in a parent
// cannot consume the opening brace of a tag in a child.
fn levels(template: &str) -> impl Iterator<Item = &str> {
    template.split(['/', '\\']).map(str::trim).filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
}

pub fn folder_substitutes_event(template: &str, event: &str) -> bool {
    levels(template).any(|level| substitutes_event(level, event))
}

/// Expand once, then pass the result as a single literal value to the shared name builder.
/// A brace in an event name or photo title must never introduce another token.
fn literal(template: &str, input: &NameInput, p: &Photo, seq: usize, event: &str) -> NameInput {
    let mut out = NameInput::new(input.file_name.clone());
    out.title = craft_naming::expand_tokens_with(template, input, seq, 1, &|name, arg, _| match (name, arg) {
        ("event", None) if !event.is_empty() => Some(event.to_string()),
        ("camera_serial_number", None) => Some(p.meta.serial_number.clone()),
        ("camera_make", None) => Some(p.meta.make.clone()),
        ("lens_make", None) => Some(p.meta.lens_make.clone()),
        _ => None,
    });
    out
}

/// The file name for both the import review and the transfer, with the original extension.
pub fn file_name(template: &str, p: &Photo, seq: usize, event: &str) -> String {
    let input = rename::name_input(p);
    craft_naming::expand("{title}", &literal(template, &input, p, seq, event), seq)
}

pub(super) fn folders(template: &str, p: &Photo, event: &str) -> Vec<String> {
    let input = rename::name_input(p);
    // Only the template supplies separators. Each expanded level goes through the shared
    // folder sanitizer, including the fallback for a level made up entirely of dots.
    levels(template).flat_map(|level| craft_naming::expand_folder("{title}", &literal(level, &input, p, 1, event), 1)).collect()
}
