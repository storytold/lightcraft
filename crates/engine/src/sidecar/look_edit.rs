//! A save over a sidecar whose profile reference (`crs:Look`) names the profile the photo has (issue #5771): the
//! file's reference is edited where it stands. Its name, group, UUID and amount become the photo's ([`edited`]), and
//! every other member another app wrote beside them (the profile's parameters, its copyright, what it supports) stays
//! byte for byte, as everything else of the file does in a merge ([`lightcraft_meta::merge_xmp`]). A reference that
//! can't be edited for sure is kept as it is.

use lightcraft_meta::CRS_NS;
use quick_xml::events::{BytesStart, Event};

const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// What a save writes of a reference: the fields of a [`crate::profile_refs::sidecar_look`] value, as XML text
/// (escaped; characters XML can't hold left out).
pub(super) struct Fields {
    pub name: String,
    pub group: Option<String>,
    pub uuid: Option<String>,
    /// As a fraction (1 = 100 %), as the field is stored.
    pub amount: f64,
}

impl Fields {
    /// The fields of `look`; `None` without a name.
    pub fn of(look: &serde_json::Value) -> Option<Fields> {
        let text = |k: &str| {
            let s = lightcraft_develop::ProfileReference::plain(look.get(k)?.as_str()?);
            (!s.is_empty()).then(|| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;"))
        };
        let amount = look.get("amount").and_then(serde_json::Value::as_f64).filter(|a| a.is_finite()).map_or(1.0, |a| (a / 100.0).clamp(0.0, 2.0));
        Some(Fields { name: text("name")?, group: text("group"), uuid: text("uuid").map(|u| u.to_ascii_uppercase()), amount })
    }

    /// The `crs:Group` element, `crs` and `rdf` written with the prefixes given (`None`: declared on the element).
    pub fn group_element(&self, crs: Option<&str>, rdf: Option<&str>) -> Option<String> {
        let g = self.group.as_ref()?;
        let (c, c_decl) = prefix_or_declared(crs, "crs", CRS_NS);
        let (r, r_decl) = prefix_or_declared(rdf, "rdf", RDF_NS);
        Some(format!(r#"<{c}:Group{c_decl}{r_decl}><{r}:Alt><{r}:li xml:lang="x-default">{g}</{r}:li></{r}:Alt></{c}:Group>"#))
    }
}

/// `prefix`, or `fallback` with its declaration when no prefix is bound to `uri` there.
fn prefix_or_declared(prefix: Option<&str>, fallback: &str, uri: &str) -> (String, String) {
    match prefix {
        Some(p) => (p.to_string(), String::new()),
        None => (fallback.to_string(), format!(r#" xmlns:{fallback}="{uri}""#)),
    }
}

/// An element of the reference as read: its namespace and local name, where its start tag starts and ends (after `>`),
/// and (once closed) where it ends.
struct Element {
    uri: Option<String>,
    local: String,
    raw_name: String,
    start: usize,
    head_end: usize,
    end: usize,
    empty: bool,
    /// Its depth below the reference (the reference: 0).
    depth: usize,
    /// Text other than white space directly in it.
    text: bool,
    /// Its attributes as written (raw name, raw value), with the namespace of a prefixed one that is no declaration.
    attrs: Vec<(String, String, Option<String>)>,
    /// The prefixes bound to `crs:` and `rdf:` in it.
    crs: Option<String>,
    rdf: Option<String>,
}

impl Element {
    fn is(&self, uri: &str, local: &str) -> bool {
        self.uri.as_deref() == Some(uri) && self.local == local
    }

    /// The value of its attribute `uri` `local`.
    fn attr(&self, uri: &str, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _, ns)| ns.as_deref() == Some(uri) && k.split_once(':').is_some_and(|(_, l)| l == local))
            .map(|(_, v, _)| v.as_str())
    }
}

type Scopes = Vec<Vec<(String, String)>>;

/// The namespace `prefix` is bound to in `scopes` (innermost last).
fn bound(scopes: &Scopes, prefix: &str) -> Option<String> {
    if prefix == "xml" {
        return Some(XML_NS.to_string());
    }
    scopes.iter().rev().find_map(|s| s.iter().rev().find(|(p, _)| p == prefix)).map(|(_, u)| u.clone()).filter(|u| !u.is_empty())
}

/// A prefix bound to `uri` in `scopes`, if any.
fn prefix_of(scopes: &Scopes, uri: &str) -> Option<String> {
    scopes.iter().rev().flatten().map(|(p, _)| p).find(|p| !p.is_empty() && bound(scopes, p).as_deref() == Some(uri)).cloned()
}

/// The element `e` opens at `start..head_end`, its declarations pushed onto `scopes`; `None` when a prefix it uses is
/// bound to nothing.
fn open(e: &BytesStart, scopes: &mut Scopes, start: usize, head_end: usize, empty: bool) -> Option<Element> {
    let mut raw = Vec::new();
    let mut decls = Vec::new();
    for a in e.attributes() {
        let a = a.ok()?;
        let key = std::str::from_utf8(a.key.as_ref()).ok()?.to_string();
        let value = std::str::from_utf8(&a.value).ok()?.to_string();
        if key == "xmlns" {
            decls.push((String::new(), value.clone()));
        } else if let Some(p) = key.strip_prefix("xmlns:") {
            decls.push((p.to_string(), value.clone()));
        }
        raw.push((key, value));
    }
    scopes.push(decls);
    let mut attrs = Vec::new();
    for (key, value) in raw {
        let uri = match key.split_once(':') {
            Some(("xmlns", _)) | None => None,
            Some((p, _)) => Some(bound(scopes, p)?),
        };
        attrs.push((key, value, uri));
    }
    let raw_name = std::str::from_utf8(e.name().as_ref()).ok()?.to_string();
    let (prefix, local) = raw_name.split_once(':').unwrap_or(("", &raw_name));
    let uri = if prefix.is_empty() { bound(scopes, "") } else { Some(bound(scopes, prefix)?) };
    let local = local.to_string();
    let (crs, rdf) = (prefix_of(scopes, CRS_NS), prefix_of(scopes, RDF_NS));
    Some(Element { uri, local, raw_name, start, head_end, end: head_end, empty, depth: 0, text: false, attrs, crs, rdf })
}

/// The elements of the one profile reference of the packet `text`, the reference first, in document order, down to
/// the members of a description in it. `None` when the packet names no reference or more than one, one in attribute
/// form, or one holding an entity reference that isn't one of XML's own (a document type's entity may stand for
/// markup).
fn reference(text: &str) -> Option<Vec<Element>> {
    let mut reader = quick_xml::Reader::from_str(text);
    let mut scopes: Scopes = Vec::new();
    // the open elements: namespace, local name, and their index in `found` when they are the reference's
    let mut stack: Vec<(Option<String>, String, Option<usize>)> = Vec::new();
    // the depth of the reference while it is open
    let mut look: Option<usize> = None;
    let mut found: Vec<Element> = Vec::new();
    let mut looks = 0usize;
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        let event = reader.read_event().ok()?;
        let after = usize::try_from(reader.buffer_position()).ok()?;
        let depth = stack.len();
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(event, Event::Empty(_));
                let mut el = open(e, &mut scopes, before, after, empty)?;
                let is = |i: usize, uri: &str, local: &str| stack.get(i).is_some_and(|(u, l, _)| u.as_deref() == Some(uri) && l == local);
                let in_rdf = depth >= 1 && is(depth - 1, RDF_NS, "RDF");
                if in_rdf && el.is(RDF_NS, "Description") && el.attr(CRS_NS, "Look").is_some() {
                    return None;
                }
                if look.is_none() && depth >= 2 && is(depth - 1, RDF_NS, "Description") && is(depth - 2, RDF_NS, "RDF") && el.is(CRS_NS, "Look") {
                    looks += 1;
                    look = Some(depth);
                }
                let (uri, local) = (el.uri.clone(), el.local.clone());
                let index = match look {
                    Some(l) if depth <= l + 2 => {
                        el.depth = depth - l;
                        found.push(el);
                        Some(found.len() - 1)
                    }
                    _ => None,
                };
                if empty {
                    scopes.pop();
                    if look == Some(depth) {
                        look = None;
                    }
                } else {
                    stack.push((uri, local, index));
                }
            }
            Event::End(_) => {
                scopes.pop();
                let (_, _, index) = stack.pop()?;
                if let Some(e) = index.and_then(|i| found.get_mut(i)) {
                    e.end = after;
                }
                if look == Some(stack.len()) {
                    look = None;
                }
            }
            Event::Text(ref t) if !t.iter().all(u8::is_ascii_whitespace) => {
                if let Some(e) = stack.last().and_then(|(_, _, i)| *i).and_then(|i| found.get_mut(i)) {
                    e.text = true;
                }
            }
            Event::CData(_) => {
                if let Some(e) = stack.last().and_then(|(_, _, i)| *i).and_then(|i| found.get_mut(i)) {
                    e.text = true;
                }
            }
            Event::GeneralRef(ref r) if look.is_some() => {
                let own = matches!(&**r, b"amp" | b"lt" | b"gt" | b"quot" | b"apos") || r.resolve_char_ref().is_ok_and(|c| c.is_some());
                if !own {
                    return None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    (looks == 1 && stack.is_empty()).then_some(found)
}

/// `text` (a sidecar, its byte order mark taken off) with its profile reference given `fields`: those stated replace
/// the file's (a group or UUID `fields` has none of stays the file's), every other member stays as written. `None`
/// when that can't be done for sure ([`reference`]; a reference that is no struct: text in it, a collection, more than
/// one description), or the result doesn't read back with `fields` and every other member of the file's reference.
pub(super) fn edited(text: &str, fields: &Fields) -> Option<String> {
    let found = reference(text)?;
    let look = found.first()?;
    // the struct the fields are members of: the reference itself (`rdf:parseType="Resource"`), or its one description
    let children: Vec<&Element> = found.iter().filter(|e| e.depth == 1).collect();
    let node = match (look.attr(RDF_NS, "parseType"), children.as_slice()) {
        (Some("Resource"), _) if !look.text => look,
        (None, [d]) if d.is(RDF_NS, "Description") && !look.text && !d.text => *d,
        _ => return None,
    };
    let stated = |uri: Option<&str>, local: &str| {
        uri == Some(CRS_NS)
            && match local {
                "Name" | "Amount" => true,
                "Group" => fields.group.is_some(),
                "UUID" => fields.uuid.is_some(),
                _ => false,
            }
    };
    // edits on `text`: the stated fields' elements out; the struct's start tag without the stated fields' attributes,
    // the fields after it (and the struct closed again when it was empty)
    let mut edits: Vec<(usize, usize, String)> = found
        .iter()
        .filter(|m| m.depth == node.depth + 1 && m.start > node.start && m.end <= node.end && stated(m.uri.as_deref(), &m.local))
        .map(|m| (m.start, m.end, String::new()))
        .collect();
    let (c, c_decl) = prefix_or_declared(node.crs.as_deref(), "crs", CRS_NS);
    let mut head = format!("<{}", node.raw_name);
    for (k, v, uri) in &node.attrs {
        if !stated(uri.as_deref(), k.split_once(':').map_or(k.as_str(), |(_, l)| l)) {
            head += &format!(" {k}=\"{}\"", v.replace('"', "&quot;"));
        }
    }
    head += &format!("><{c}:Name{c_decl}>{}</{c}:Name><{c}:Amount{c_decl}>{}</{c}:Amount>", fields.name, fields.amount);
    if let Some(u) = &fields.uuid {
        head += &format!("<{c}:UUID{c_decl}>{u}</{c}:UUID>");
    }
    head += &fields.group_element(node.crs.as_deref(), node.rdf.as_deref()).unwrap_or_default();
    if node.empty {
        head += &format!("</{}>", node.raw_name);
    }
    edits.push((node.start, node.head_end, head));
    edits.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(text.len() + 512);
    let mut from = 0;
    for (s, e, r) in &edits {
        out.push_str(text.get(from..*s)?);
        out.push_str(r);
        from = *e;
    }
    out.push_str(text.get(from..)?);
    read_back(text, &out, fields).then_some(out)
}

/// Whether `out` names the profile by `fields` and keeps every other member of `text`'s reference as it read.
fn read_back(text: &str, out: &str, fields: &Fields) -> bool {
    let (Ok(was), Ok(now)) = (lightcraft_meta::parse_xmp(text), lightcraft_meta::parse_xmp(out)) else { return false };
    let others = |d: &lightcraft_meta::XmpData| -> Vec<(String, Vec<String>)> {
        d.properties
            .iter()
            .filter(|(k, _)| {
                k.strip_prefix("crs:Look/").is_some_and(|m| {
                    let field = m.split('/').next().unwrap_or(m);
                    !matches!(field, "crs:Name" | "crs:Amount")
                        && !(field == "crs:Group" && fields.group.is_some())
                        && !(field == "crs:UUID" && fields.uuid.is_some())
                })
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let unescaped = |s: &str| s.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    let field = |k: &str| now.properties.get(&format!("crs:Look/crs:{k}")).and_then(|v| v.first()).map(String::as_str);
    others(&was) == others(&now)
        && field("Name") == Some(unescaped(&fields.name).as_str())
        && field("Amount").and_then(|a| a.parse::<f64>().ok()) == Some(fields.amount)
        && fields.uuid.as_deref().is_none_or(|u| field("UUID") == Some(u))
        && fields.group.as_deref().is_none_or(|g| field("Group") == Some(unescaped(g).as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">"#;
    const TAIL: &str = "</rdf:Description></rdf:RDF></x:xmpmeta>";
    const MEMBERS: &str =
        r#"<crs:Parameters><rdf:Description crs:Version="15.0" crs:Amount="0.9"/></crs:Parameters><crs:Copyright>Pack &amp; co&#1;</crs:Copyright>"#;

    fn packet(look: &str) -> String {
        format!("{HEAD}{look}{TAIL}")
    }

    fn fields(uuid: Option<&str>) -> Fields {
        let mut look = serde_json::json!({"name": "Soft <1>", "group": "Pack", "amount": 60.0});
        if let Some(u) = uuid {
            look["uuid"] = serde_json::json!(u);
        }
        Fields::of(&look).unwrap()
    }

    /// What a reader takes from `text`: the reference ([`crate::profile_refs::look_ref`]) and its members.
    fn read(text: &str) -> (serde_json::Value, Vec<(String, Vec<String>)>) {
        let d = lightcraft_meta::parse_xmp(text).unwrap();
        let members = d
            .properties
            .iter()
            .filter(|(k, _)| k.starts_with("crs:Look/crs:Parameters") || k.starts_with("crs:Look/crs:Copyright"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        (crate::profile_refs::look_ref(&d.properties).unwrap(), members)
    }

    /// Every struct form a reference takes is edited the same: the four fields the photo's, the other members' bytes
    /// as they were (a character reference XML forbids included: never written as the raw character).
    #[test]
    fn every_struct_form_keeps_its_members_byte_for_byte() {
        let forms = [
            format!(r#"<crs:Look><rdf:Description crs:Name="Soft &lt;1&gt;" crs:Amount="1">{MEMBERS}</rdf:Description></crs:Look>"#),
            format!(
                r#"<crs:Look><rdf:Description><crs:Name>Soft</crs:Name><crs:Amount rdf:datatype="x">1</crs:Amount><crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Old</rdf:li></rdf:Alt></crs:Group>{MEMBERS}</rdf:Description></crs:Look>"#
            ),
            format!(r#"<crs:Look rdf:parseType="Resource"><crs:Name>Soft</crs:Name>{MEMBERS}</crs:Look>"#),
            format!(
                r#"<crs:Look><rdf:Description xmlns:c="http://ns.adobe.com/camera-raw-settings/1.0/" c:Name="Soft" c:UUID="OLD">{MEMBERS}</rdf:Description></crs:Look>"#
            ),
        ];
        for form in forms {
            let text = packet(&form);
            let (_, members) = read(&text);
            let out = edited(&text, &fields(Some("abc"))).unwrap_or_else(|| panic!("{form}"));
            assert!(out.contains(MEMBERS), "{out}");
            // each field once, whatever form and prefix the file gave it
            let look = out.replace(MEMBERS, "");
            for f in ["Name", "Amount", "UUID", "Group"] {
                // (a start tag `<p:F` or an attribute ` p:F=`, not an end tag)
                let named = look
                    .match_indices(&format!(":{f}"))
                    .filter(|(i, _)| look[i + f.len() + 1..].starts_with(['=', '>', ' ']))
                    .filter(|(i, _)| look[..*i].trim_end_matches(|c: char| c.is_ascii_alphanumeric()).ends_with(['<', ' ', '\n']))
                    .count();
                assert_eq!(named, 1, "{f} once: {out}");
            }
            assert!(!out.contains('\u{1}'), "{out}");
            let (look, now) = read(&out);
            assert_eq!(now, members, "{out}");
            assert_eq!(
                (look["name"].as_str(), look["group"].as_str(), look["uuid"].as_str(), look["amount"].as_f64()),
                (Some("Soft <1>"), Some("Pack"), Some("abc"), Some(60.0)),
                "{out}"
            );
        }
        // an empty struct opened up; no `crs:` prefix in scope: declared on the fields
        let bare = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about=""><Look xmlns="http://ns.adobe.com/camera-raw-settings/1.0/"><rdf:Description Name="x"/></Look></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        if let Some(out) = edited(bare, &fields(None)) {
            assert_eq!(read(&out).0["name"].as_str(), Some("Soft <1>"), "{out}");
        }
    }

    /// A group or UUID the photo's reference doesn't name stays the file's.
    #[test]
    fn a_field_not_stated_stays_the_files() {
        let text = packet(&format!(
            r#"<crs:Look><rdf:Description crs:Name="Soft" crs:UUID="FEED"><crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Old</rdf:li></rdf:Alt></crs:Group>{MEMBERS}</rdf:Description></crs:Look>"#
        ));
        let mut f = fields(None);
        f.group = None;
        let (look, _) = read(&edited(&text, &f).unwrap());
        assert_eq!((look["group"].as_str(), look["uuid"].as_str()), (Some("Old"), Some("feed")));
    }

    /// What can't be edited for sure is left alone (`None`): no reference, two, one in attribute form, a document type's
    /// entity in it, text where its fields are.
    #[test]
    fn what_cant_be_edited_for_sure_is_none() {
        let one = format!(r#"<crs:Look><rdf:Description crs:Name="Soft">{MEMBERS}</rdf:Description></crs:Look>"#);
        let cases = [
            packet(""),
            packet(&format!("{one}{one}")),
            format!(
                r#"{}<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Look="Soft"/>{}"#,
                &HEAD[..HEAD.find("<rdf:Description").unwrap()],
                "</rdf:RDF></x:xmpmeta>"
            ),
            format!(
                "<!DOCTYPE x:xmpmeta [<!ENTITY e \"<crs:Name>Hard</crs:Name>\">]>{}",
                packet(&one.replace("<crs:Parameters>", "&e;<crs:Parameters>"))
            ),
            packet(r#"<crs:Look><rdf:Description crs:Name="Soft"/>text</crs:Look>"#),
            packet(r#"<crs:Look rdf:parseType="Resource">text<crs:Name>Soft</crs:Name></crs:Look>"#),
        ];
        for text in cases {
            assert_eq!(edited(&text, &fields(None)), None, "{text}");
        }
    }
}
