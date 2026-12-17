//! An import can supply one extra tag, shared by its file and folder templates.
use super::Photo;
use crate::rename;
use craft_naming::NameInput;

pub const EVENT_TOKEN: rename::TokenHelp =
    rename::TokenHelp { tag: "{event}", aliases: &[], meaning: "Event name for this import. Enter {event} to keep the tag as text." };

/// Whether one of the shared template engine's unknown tags is the import-only tag.
pub fn event_tag(tag: &str) -> bool {
    tag.strip_prefix('{').and_then(|s| s.strip_suffix('}')).is_some_and(|s| s.trim().eq_ignore_ascii_case("event"))
}

pub fn uses_event(template: &str) -> bool {
    substitutes_event(template, "")
}

/// Older engines keep unknown tags exactly as typed. They produce the same
/// name when the event repeats every event tag, including its spelling.
pub fn substitutes_event(template: &str, event: &str) -> bool {
    let event = event.trim();
    rename::unknown_tokens(template).iter().any(|tag| event_tag(tag) && tag != event)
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
fn literal(template: &str, input: &NameInput, seq: usize, event: &str) -> NameInput {
    let mut out = NameInput::new(input.file_name.clone());
    out.title =
        craft_naming::expand_tokens_with(template, input, seq, 1, &|name, arg, _| (name == "event" && arg.is_none()).then(|| event.to_string()));
    out
}

/// The file name for both the import review and the transfer, with the original extension.
pub fn file_name(template: &str, p: &Photo, seq: usize, event: &str) -> String {
    if event.is_empty() {
        return rename::expand(template, p, seq);
    }
    let input = rename::name_input(p);
    craft_naming::expand("{title}", &literal(template, &input, seq, event), seq)
}

pub(super) fn folders(template: &str, p: &Photo, event: &str) -> Vec<String> {
    if event.is_empty() {
        return rename::expand_folder(template, p, 1);
    }
    let input = rename::name_input(p);
    // Only the template supplies separators. Each expanded level goes through the shared
    // folder sanitizer, including the fallback for a level made up entirely of dots.
    levels(template).flat_map(|level| craft_naming::expand_folder("{title}", &literal(level, &input, 1, event), 1)).collect()
}
