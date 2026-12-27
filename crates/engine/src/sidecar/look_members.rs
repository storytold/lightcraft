//! The members of a profile reference (`crs:Look`) beside its name, group, UUID and amount (issue #5771): the other
//! app's `crs:Parameters`, `crs:Copyright`, `crs:Supports…` flags, which a reader without the profile needs. They are
//! read from a packet whole, kept with the reference ([`lightcraft_develop::ProfileReference::members`]) and written
//! back by every writer ([`super::with_look`]), so no packet written from the settings names the profile with fewer
//! members than the one it was read from.
//!
//! Each member is kept as a self-contained element in one canonical form: `crs:` and `rdf:` prefixes for their
//! namespaces (in scope wherever a reference is written), any other namespace declared on the member itself, its
//! attributes in their order, its text as read. Reading that form gives it back unchanged, and anything written is
//! first read again ([`canonical_member`]), so a member taken from JSON can't put anything but one element into a
//! packet. The members of a reference are bounded ([`MAX_MEMBERS_BYTES`]); a reference with more, or one that can't
//! be read for sure (an entity this reader doesn't know, a second reference, a value that is no struct), is
//! [`Members::Unreadable`], and a save over a file naming that profile keeps the file's reference as it is.

use lightcraft_meta::CRS_NS;
use quick_xml::events::Event;

const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// The most bytes the members of one reference are kept to, in their canonical form. A reference's members are
/// usually a few kilobytes (the profile's tables are properties of their own beside the reference, `crs:Table_…`,
/// not members of it).
pub(crate) const MAX_MEMBERS_BYTES: usize = 16 * 1024;
/// The deepest element nesting below the reference that is read.
const MAX_DEPTH: usize = 32;
/// The most elements below the reference that are read.
const MAX_NODES: usize = 2048;

/// The members of the profile reference of a packet ([`read`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Members {
    /// Every member but the name, group, UUID and amount, in their canonical form (see the module docs).
    Read(Vec<String>),
    /// There is a reference, and its members can't be read for sure.
    Unreadable,
}

/// An element as read.
#[derive(Clone, Debug, Default)]
struct Node {
    uri: String,
    local: String,
    /// `(namespace, local name, value)`, namespace `None` unprefixed; declarations left out.
    attrs: Vec<(Option<String>, String, String)>,
    children: Vec<Node>,
    text: String,
    /// Written as `<…/>`.
    empty: bool,
    /// Something of it couldn't be read for sure (a prefix bound to nothing, an attribute with an entity this reader
    /// doesn't know): a value of the reference can't hold it, the rest of the packet may.
    unsure: bool,
}

impl Node {
    fn is(&self, uri: &str, local: &str) -> bool {
        self.uri == uri && self.local == local
    }
}

/// Why a reading stopped: the text can't be read for sure.
struct NotRead;

/// The namespace `prefix` is bound to in `scopes` (innermost last); `""` is the default namespace.
fn bound(scopes: &[Vec<(String, String)>], prefix: &str) -> Option<String> {
    match prefix {
        "xml" => return Some(XML_NS.to_string()),
        "xmlns" => return None,
        _ => {}
    }
    scopes.iter().rev().find_map(|s| s.iter().rev().find(|(p, _)| p == prefix)).map(|(_, uri)| uri.clone()).filter(|uri| !uri.is_empty())
}

/// The element `e` opens, its namespace declarations pushed onto `scopes`.
fn open(e: &quick_xml::events::BytesStart, scopes: &mut Vec<Vec<(String, String)>>, empty: bool) -> Result<Node, NotRead> {
    let mut decls = Vec::new();
    let mut raw = Vec::new();
    let mut unsure = false;
    for a in e.attributes() {
        let a = a.map_err(|_| NotRead)?;
        let key = std::str::from_utf8(a.key.as_ref()).map_err(|_| NotRead)?.to_string();
        let Ok(value) = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(std::borrow::Cow::into_owned) else {
            unsure = true;
            continue;
        };
        if key == "xmlns" {
            decls.push((String::new(), value));
        } else if let Some(p) = key.strip_prefix("xmlns:") {
            decls.push((p.to_string(), value));
        } else {
            raw.push((key, value));
        }
    }
    scopes.push(decls);
    let name = std::str::from_utf8(e.name().as_ref()).map_err(|_| NotRead)?.to_string();
    let (prefix, local) = name.split_once(':').unwrap_or(("", &name));
    // (an element in no namespace is no property)
    let uri = bound(scopes, prefix).unwrap_or_default();
    unsure |= uri.is_empty();
    let mut attrs = Vec::new();
    for (key, value) in raw {
        match key.split_once(':') {
            Some((p, l)) => match bound(scopes, p) {
                Some(ns) => attrs.push((Some(ns), l.to_string(), value)),
                None => unsure = true,
            },
            None => attrs.push((None, key, value)),
        }
    }
    Ok(Node { uri, local: local.to_string(), attrs, children: Vec::new(), text: String::new(), empty, unsure })
}

/// The text a reference `&name;` stands for: a character reference or one of XML's own entities.
fn reference(r: &quick_xml::events::BytesRef) -> Result<String, NotRead> {
    if let Some(c) = r.resolve_char_ref().map_err(|_| NotRead)? {
        return Ok(c.to_string());
    }
    let name = r.decode().map_err(|_| NotRead)?;
    let c = match name.as_ref() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        // (an entity a document type declares: not expanded here)
        _ => return Err(NotRead),
    };
    Ok(c.to_string())
}

/// The elements of `text` that `keep` picks (given each element's ancestors, outermost first, and the element), read
/// whole, in document order; `scopes` starts with the namespaces in scope around `text`.
fn read_elements(text: &str, mut scopes: Vec<Vec<(String, String)>>, keep: impl Fn(&[Node], &Node) -> bool) -> Result<Vec<Node>, NotRead> {
    let mut reader = quick_xml::Reader::from_str(text);
    // (`check_end_names` is on: a mismatched end tag is an error)
    let mut ancestors: Vec<Node> = Vec::new();
    // the depth of the ancestor a kept element is being read under, and the element itself
    let mut kept: Option<usize> = None;
    let mut out = Vec::new();
    let mut nodes = 0usize;
    loop {
        let event = reader.read_event().map_err(|_| NotRead)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(event, Event::Empty(_));
                let node = open(e, &mut scopes, empty)?;
                if kept.is_some() {
                    nodes += 1;
                    if nodes > MAX_NODES || ancestors.len().saturating_sub(kept.unwrap_or(0)) > MAX_DEPTH {
                        return Err(NotRead);
                    }
                } else if keep(&ancestors, &node) {
                    kept = Some(ancestors.len());
                }
                if kept.is_some() && node.unsure {
                    return Err(NotRead);
                }
                ancestors.push(node);
                if empty {
                    close(&mut ancestors, &mut scopes, &mut kept, &mut out)?;
                }
            }
            Event::End(_) => close(&mut ancestors, &mut scopes, &mut kept, &mut out)?,
            Event::Text(t) if kept.is_some() => {
                let t = t.xml10_content().map_err(|_| NotRead)?;
                ancestors.last_mut().ok_or(NotRead)?.text.push_str(&t);
            }
            Event::CData(t) if kept.is_some() => {
                let t = t.decode().map_err(|_| NotRead)?;
                ancestors.last_mut().ok_or(NotRead)?.text.push_str(&t);
            }
            Event::GeneralRef(r) if kept.is_some() => {
                let t = reference(&r)?;
                ancestors.last_mut().ok_or(NotRead)?.text.push_str(&t);
            }
            Event::Eof => break,
            // (comments, processing instructions, the declaration, a document type: no part of any value)
            _ => {}
        }
    }
    if ancestors.is_empty() { Ok(out) } else { Err(NotRead) }
}

/// Ends the innermost open element: into its parent, or (a kept element) into `out`.
fn close(ancestors: &mut Vec<Node>, scopes: &mut Vec<Vec<(String, String)>>, kept: &mut Option<usize>, out: &mut Vec<Node>) -> Result<(), NotRead> {
    let node = ancestors.pop().ok_or(NotRead)?;
    scopes.pop();
    match *kept {
        Some(depth) if depth == ancestors.len() => {
            *kept = None;
            out.push(node);
        }
        Some(_) => ancestors.last_mut().ok_or(NotRead)?.children.push(node),
        None => {}
    }
    Ok(())
}

/// The members of the packet `text`'s profile reference: `None` when it has none (no `crs:Look` property of a
/// description of the packet).
pub(crate) fn read(text: &str) -> Option<Members> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let is_reference = |ancestors: &[Node], n: &Node| {
        n.is(CRS_NS, "Look")
            && ancestors.len() >= 2
            && ancestors.last().is_some_and(|d| d.is(RDF_NS, "Description"))
            && ancestors.get(ancestors.len() - 2).is_some_and(|r| r.is(RDF_NS, "RDF"))
    };
    // (a quick look first: most packets name no profile)
    if !text.contains("Look") {
        return None;
    }
    let looks = match read_elements(text, Vec::new(), is_reference) {
        Ok(looks) => looks,
        // can't tell what the packet holds: a reference in it can't be read
        Err(NotRead) => {
            return lightcraft_meta::parse_xmp(text)
                .ok()
                .filter(|d| d.properties.keys().any(|k| k.starts_with("crs:Look")))
                .map(|_| Members::Unreadable);
        }
    };
    let attribute_form = || {
        lightcraft_meta::parse_xmp(text)
            .is_ok_and(|d| d.properties.contains_key("crs:Look") && !d.properties.keys().any(|k| k.starts_with("crs:Look/")))
    };
    match looks.as_slice() {
        [] if attribute_form() => Some(Members::Unreadable),
        [] => None,
        [look] => Some(members_of(look).map_or(Members::Unreadable, Members::Read)),
        // (which one a reader takes is not certain)
        _ => Some(Members::Unreadable),
    }
}

/// The members of the reference `look`, in their canonical form, but for the name, group, UUID and amount.
fn members_of(look: &Node) -> Result<Vec<String>, NotRead> {
    let parse_type = look.attrs.iter().find(|(ns, l, _)| ns.as_deref() == Some(RDF_NS) && l == "parseType").map(|(_, _, v)| v.as_str());
    let field_attrs = |n: &Node| -> Vec<Node> {
        n.attrs
            .iter()
            .filter(|(ns, _, _)| ns.as_deref().is_some_and(|ns| ns != RDF_NS && ns != XML_NS))
            .map(|(ns, l, v)| Node { uri: ns.clone().unwrap_or_default(), local: l.clone(), text: v.clone(), ..Default::default() })
            .collect()
    };
    let whitespace = |n: &Node| n.text.trim().is_empty();
    // its fields: the reference's own description's attributes and children, or (`rdf:parseType="Resource"`, or no
    // description) the reference's own
    let fields: Vec<Node> = match (parse_type, look.children.as_slice()) {
        (None, [d]) if d.is(RDF_NS, "Description") && whitespace(look) => {
            if !whitespace(d) {
                return Err(NotRead);
            }
            field_attrs(d).into_iter().chain(d.children.iter().cloned()).collect()
        }
        (None, []) if whitespace(look) => field_attrs(look),
        (Some("Resource"), children) if whitespace(look) => field_attrs(look).into_iter().chain(children.iter().cloned()).collect(),
        // a literal, a collection or a description with company: no struct
        _ => return Err(NotRead),
    };
    let mut out: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for f in fields.iter().filter(|f| !(f.uri == CRS_NS && matches!(f.local.as_str(), "Name" | "Group" | "UUID" | "Amount"))) {
        let member = write_member(f)?;
        bytes = bytes.saturating_add(member.len());
        if bytes > MAX_MEMBERS_BYTES {
            return Err(NotRead);
        }
        out.push(member);
    }
    Ok(out)
}

/// `node` written in the canonical form of a member (see the module docs).
fn write_member(node: &Node) -> Result<String, NotRead> {
    // the namespaces other than `crs:`, `rdf:` and `xml:` it uses, in the order they come
    let mut foreign: Vec<String> = Vec::new();
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        for uri in std::iter::once(Some(&n.uri)).chain(n.attrs.iter().map(|(ns, _, _)| ns.as_ref())).flatten() {
            if ![CRS_NS, RDF_NS, XML_NS].contains(&uri.as_str()) && !foreign.contains(uri) {
                foreign.push(uri.clone());
            }
        }
        // (children in document order: pushed last to first)
        pending.extend(n.children.iter().rev());
    }
    let prefix = |uri: &str| -> String {
        match uri {
            CRS_NS => "crs".to_string(),
            RDF_NS => "rdf".to_string(),
            XML_NS => "xml".to_string(),
            _ => format!("ns{}", foreign.iter().position(|u| u == uri).map_or(0, |i| i + 1)),
        }
    };
    let mut out = String::new();
    write_node(node, &prefix, Some(&foreign), &mut out, 0)?;
    Ok(out)
}

fn escape(s: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            // (as read back: an attribute's tab or line break, and any carriage return, are characters, not blanks)
            '\t' if attribute => out.push_str("&#9;"),
            '\n' if attribute => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

fn write_node(n: &Node, prefix: &dyn Fn(&str) -> String, declare: Option<&[String]>, out: &mut String, depth: usize) -> Result<(), NotRead> {
    if depth > MAX_DEPTH {
        return Err(NotRead);
    }
    let name = format!("{}:{}", prefix(&n.uri), n.local);
    out.push('<');
    out.push_str(&name);
    for uri in declare.unwrap_or_default() {
        out.push_str(&format!(" xmlns:{}=\"{}\"", prefix(uri), escape(uri, true)));
    }
    for (ns, local, value) in &n.attrs {
        let key = ns.as_deref().map_or_else(|| local.clone(), |ns| format!("{}:{local}", prefix(ns)));
        out.push_str(&format!(" {key}=\"{}\"", escape(value, true)));
    }
    if n.children.is_empty() && n.text.is_empty() && n.empty {
        out.push_str("/>");
        return Ok(());
    }
    out.push('>');
    if n.children.is_empty() {
        out.push_str(&escape(&n.text, false));
    } else if !n.text.trim().is_empty() {
        // (text beside elements is no value XMP has)
        return Err(NotRead);
    }
    for c in &n.children {
        write_node(c, prefix, None, out, depth + 1)?;
    }
    out.push_str(&format!("</{name}>"));
    Ok(())
}

/// The member `xml` (one element) in its canonical form, read again: `None` when it is not one well-formed element
/// with a namespace, or is the name, group, UUID or amount, which a reference states of its own.
pub(crate) fn canonical_member(xml: &str) -> Option<String> {
    let context = vec![vec![("crs".to_string(), CRS_NS.to_string()), ("rdf".to_string(), RDF_NS.to_string())]];
    let nodes = read_elements(xml, context, |ancestors, _| ancestors.is_empty()).ok()?;
    let [node] = nodes.as_slice() else { return None };
    if xml.trim() != xml || (node.uri == CRS_NS && matches!(node.local.as_str(), "Name" | "Group" | "UUID" | "Amount")) {
        return None;
    }
    write_member(node).ok()
}

/// The namespace and local name of the member `xml` (in its canonical form), which tells members apart.
pub(crate) fn member_name(xml: &str) -> Option<(String, String)> {
    let context = vec![vec![("crs".to_string(), CRS_NS.to_string()), ("rdf".to_string(), RDF_NS.to_string())]];
    let nodes = read_elements(xml, context, |ancestors, _| ancestors.is_empty()).ok()?;
    let [node] = nodes.as_slice() else { return None };
    Some((node.uri.clone(), node.local.clone()))
}

/// `kept` and `fresh` (members of two references to one profile) together: every member of either, the one of `fresh`
/// where both have it, within [`MAX_MEMBERS_BYTES`] (`None` past it).
pub(crate) fn joined(kept: &[String], fresh: &[String]) -> Option<Vec<String>> {
    let names: Vec<Option<(String, String)>> = fresh.iter().map(|m| member_name(m)).collect();
    let mut out: Vec<String> = kept.iter().filter(|m| member_name(m).is_none_or(|n| !names.contains(&Some(n)))).cloned().collect();
    out.extend(fresh.iter().cloned());
    (out.iter().map(String::len).sum::<usize>() <= MAX_MEMBERS_BYTES).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(look: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:o="urn:other">{look}</rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    const PARAMS: &str = r#"<crs:Parameters><rdf:Description crs:Version="15.0" crs:Amount="0.9" crs:Contrast2012="+12"/></crs:Parameters>"#;

    /// Every form a reference's struct is written in gives the same members, the name, group, UUID and amount left
    /// out, a nested reference's own amount kept; and each reads back as itself.
    #[test]
    fn every_struct_form_gives_the_same_members() {
        let group = r#"<crs:Group><rdf:Alt><rdf:li xml:lang="x-default">G</rdf:li></rdf:Alt></crs:Group>"#;
        let want = vec![PARAMS.to_string(), "<crs:Copyright>A &amp; B</crs:Copyright>".to_string()];
        for look in [
            format!(
                r#"<crs:Look><rdf:Description crs:Name="N" crs:Amount="1" crs:Copyright="A &amp; B">{group}{PARAMS}</rdf:Description></crs:Look>"#
            ),
            format!(
                r#"<crs:Look rdf:parseType="Resource"><crs:Name>N</crs:Name><crs:Amount>1</crs:Amount>{group}{PARAMS}<crs:Copyright>A &amp; B</crs:Copyright></crs:Look>"#
            ),
            format!(
                r#"<crs:Look><rdf:Description crs:Name="N"><crs:Amount>1.0e0</crs:Amount><crs:UUID>U</crs:UUID>{PARAMS}<crs:Copyright><![CDATA[A & B]]></crs:Copyright></rdf:Description></crs:Look>"#
            ),
        ] {
            let Some(Members::Read(mut got)) = read(&packet(&look)) else { panic!("not read: {look}") };
            got.sort();
            let mut want = want.clone();
            want.sort();
            assert_eq!(got, want, "{look}");
            for m in &got {
                assert_eq!(canonical_member(m).as_deref(), Some(m.as_str()));
            }
        }
    }

    /// What can't be read for sure is unreadable, not read as fewer members: an entity a document type declares, a
    /// second reference, a struct with text, a member past the bound. A document type with nothing in it, and a
    /// reference nested in the parameters, are read.
    #[test]
    fn what_cant_be_read_for_sure_is_unreadable() {
        let look = format!(r#"<crs:Look><rdf:Description crs:Name="N">{PARAMS}</rdf:Description></crs:Look>"#);
        let doctype = format!("<!DOCTYPE x:xmpmeta>{}", packet(&look));
        assert_eq!(read(&doctype), Some(Members::Read(vec![PARAMS.to_string()])));
        let nested = format!(
            r#"<crs:Look><rdf:Description crs:Name="N"><crs:Parameters><rdf:Description><crs:Look><rdf:Description crs:Name="Inner"/></crs:Look></rdf:Description></crs:Parameters></rdf:Description></crs:Look>"#
        );
        assert!(matches!(read(&packet(&nested)), Some(Members::Read(m)) if m.len() == 1 && m[0].contains("Inner")));
        let entity = format!(
            r#"<!DOCTYPE x:xmpmeta [<!ENTITY who "Pack">]>{}"#,
            packet(r#"<crs:Look><rdf:Description crs:Name="N"><crs:Copyright>&who;</crs:Copyright></rdf:Description></crs:Look>"#)
        );
        let big = format!(
            r#"<crs:Look><rdf:Description crs:Name="N"><crs:Copyright>{}</crs:Copyright></rdf:Description></crs:Look>"#,
            "x".repeat(MAX_MEMBERS_BYTES)
        );
        for text in [
            packet(&format!("{look}</rdf:Description><rdf:Description rdf:about=\"\" xmlns:crs=\"{CRS_NS}\">{look}")),
            packet(r#"<crs:Look><rdf:Description crs:Name="N"/>text</crs:Look>"#),
            packet(&big),
        ] {
            assert_eq!(read(&text), Some(Members::Unreadable), "{text}");
        }
        assert_ne!(read(&entity), Some(Members::Read(Vec::new())), "an entity is no empty member list");
        assert!(!matches!(read(&entity), Some(Members::Read(m)) if !m.iter().any(|m| m.contains("Pack"))));
        assert_eq!(read(&packet("")), None);
    }

    /// A member in another namespace declares it, whatever prefix the file gave it; a member from JSON that is more
    /// than one element, or none, is no member.
    #[test]
    fn a_member_is_one_element_that_stands_alone() {
        let look = r#"<crs:Look><rdf:Description crs:Name="N" o:Flag="1"><o:Note o:k="v&#9;w">t</o:Note></rdf:Description></crs:Look>"#;
        let Some(Members::Read(got)) = read(&packet(look)) else { panic!() };
        assert_eq!(
            got,
            vec![
                r#"<ns1:Flag xmlns:ns1="urn:other">1</ns1:Flag>"#.to_string(),
                r#"<ns1:Note xmlns:ns1="urn:other" ns1:k="v&#9;w">t</ns1:Note>"#.to_string()
            ]
        );
        for bad in ["<crs:A/><crs:B/>", "text", "<crs:A>", "<A/>", " <crs:A/>", "<crs:Amount>1</crs:Amount>", "<crs:A>&who;</crs:A>"] {
            assert_eq!(canonical_member(bad), None, "{bad}");
        }
        assert_eq!(canonical_member("<crs:A x='1'/>").as_deref(), Some(r#"<crs:A x="1"/>"#));
    }

    /// Joined, the members of both references are kept, the fresh one's where both have one.
    #[test]
    fn joined_members_keep_both_the_fresh_ones_first() {
        let kept = vec!["<crs:A>1</crs:A>".to_string(), "<crs:B>1</crs:B>".to_string()];
        let fresh = vec!["<crs:B>2</crs:B>".to_string(), "<crs:C>2</crs:C>".to_string()];
        assert_eq!(joined(&kept, &fresh), Some(vec!["<crs:A>1</crs:A>".to_string(), "<crs:B>2</crs:B>".to_string(), "<crs:C>2</crs:C>".to_string()]));
        let big = vec![format!("<crs:D>{}</crs:D>", "x".repeat(MAX_MEMBERS_BYTES))];
        assert_eq!(joined(&kept, &big), None);
    }
}
