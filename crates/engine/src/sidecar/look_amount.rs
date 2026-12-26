//! Setting the amount of the profile reference (`crs:Look`) in an existing sidecar's text, every other byte as it
//! was (issue #5771): a save that keeps the file's reference to the photo's own profile keeps all its members (the
//! other app's `crs:Parameters`, `crs:Copyright`, `crs:Supports…` flags), and only the amount follows the settings.
//!
//! Only the reference's own amount is touched: an attribute or a child element of the reference's struct, in any
//! prefix bound to the `crs` namespace, never one nested deeper (inside `crs:Parameters`). Text that can't be read
//! that far for sure (malformed, a document type declaration, more than one reference or amount, an amount that is
//! not a plain number) gives `None`, and the caller replaces the reference instead. A reference without an amount is
//! given one: an attribute of its description, or (an `rdf:parseType="Resource"` struct) a first member written in
//! the reference's own prefix.

use lightcraft_meta::CRS_NS;

const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// An attribute: its namespace (`None` unprefixed), local name and the byte range of its value (inside the quotes).
struct Attr {
    ns: Option<String>,
    local: String,
    value: (usize, usize),
    /// A namespace declaration (`xmlns`, `xmlns:p`).
    decl: bool,
}

/// An element as read from the text.
struct Element {
    ns: Option<String>,
    /// The prefix of its name (`""` unprefixed).
    prefix: String,
    local: String,
    parent: Option<usize>,
    attrs: Vec<Attr>,
    /// The prefixes it declares and their namespaces (`""` for the default namespace).
    decls: Vec<(String, String)>,
    /// Where its start tag ends: the byte of its `/>` or `>`.
    head_end: usize,
    /// Its content's byte range (none for an empty element `<…/>`).
    content: Option<(usize, usize)>,
    /// Child elements, in order.
    children: Vec<usize>,
    /// Holds markup other than elements (a comment, CDATA, a processing instruction).
    other_markup: bool,
}

/// The namespace `prefix` is bound to at element `at` (`""`: the default namespace).
fn namespace(elements: &[Element], at: Option<usize>, prefix: &str) -> Option<String> {
    match prefix {
        "xml" => return Some(XML_NS.to_string()),
        "xmlns" => return None,
        _ => {}
    }
    let mut cur = at;
    // (each step goes to a parent read earlier, so the walk ends)
    while let Some(i) = cur {
        let e = elements.get(i)?;
        if let Some((_, uri)) = e.decls.iter().find(|(p, _)| p == prefix) {
            return (!uri.is_empty()).then(|| uri.clone());
        }
        cur = e.parent;
    }
    None
}

/// A prefix bound to `uri` at element `at` (the nearest declaration that isn't shadowed), if any.
fn prefix_of(elements: &[Element], at: usize, uri: &str) -> Option<String> {
    let mut cur = Some(at);
    while let Some(i) = cur {
        let e = elements.get(i)?;
        for (p, u) in &e.decls {
            if !p.is_empty() && u == uri && namespace(elements, Some(at), p).as_deref() == Some(uri) {
                return Some(p.clone());
            }
        }
        cur = e.parent;
    }
    None
}

/// The start tag at `lt` in `text`: its name, its attributes with the byte ranges of their values, where it ends (the
/// byte of its `/>` or `>`) and whether it is empty (`/>`).
type StartTag = (String, Vec<(String, (usize, usize))>, usize, bool);

fn start_tag(text: &str, lt: usize) -> Option<StartTag> {
    let mut k = lt + 1;
    let name_len = text.get(k..)?.find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')?;
    let name = text.get(k..k + name_len)?.to_string();
    if name.is_empty() {
        return None;
    }
    k += name_len;
    let mut raw: Vec<(String, (usize, usize))> = Vec::new();
    loop {
        let tail = text.get(k..)?;
        let ws = tail.len() - tail.trim_start().len();
        k += ws;
        let tail = text.get(k..)?;
        if tail.starts_with("/>") {
            return Some((name, raw, k, true));
        }
        if tail.starts_with('>') {
            return Some((name, raw, k, false));
        }
        if ws == 0 {
            return None;
        }
        let eq = tail.find('=')?;
        let attr = tail.get(..eq)?.trim_end();
        if attr.is_empty() || attr.contains(|c: char| c.is_ascii_whitespace() || c == '<' || c == '>' || c == '/') {
            return None;
        }
        k += eq + 1;
        let tail = text.get(k..)?;
        k += tail.len() - tail.trim_start().len();
        let quote = text.get(k..)?.chars().next().filter(|q| *q == '"' || *q == '\'')?;
        let len = text.get(k + 1..)?.find(quote)?;
        if text.get(k + 1..k + 1 + len)?.contains('<') {
            return None;
        }
        raw.push((attr.to_string(), (k + 1, k + 1 + len)));
        k += len + 2;
    }
}

/// The elements of `text`, in document order, or `None` when it isn't well-formed as far as this reader goes.
fn elements(text: &str) -> Option<Vec<Element>> {
    let mut out: Vec<Element> = Vec::new();
    let mut open: Vec<(usize, String)> = Vec::new();
    let mut i = 0;
    while let Some(lt) = text.get(i..)?.find('<').map(|k| i + k) {
        let rest = text.get(lt..)?;
        let skip = |end: &str, from: usize| rest.get(from..).and_then(|r| r.find(end)).map(|k| lt + from + k + end.len());
        let markup = if rest.starts_with("<!--") {
            Some(skip("-->", 4)?)
        } else if rest.starts_with("<![CDATA[") {
            Some(skip("]]>", 9)?)
        } else if rest.starts_with("<?") {
            Some(skip("?>", 2)?)
        } else if rest.starts_with("<!") {
            // a document type declaration can define entities this reader doesn't expand
            return None;
        } else {
            None
        };
        if let Some(next) = markup {
            if let Some((top, _)) = open.last()
                && let Some(e) = out.get_mut(*top)
            {
                e.other_markup = true;
            }
            i = next;
            continue;
        }
        if let Some(close) = rest.strip_prefix("</") {
            let gt = close.find('>')?;
            let name = close.get(..gt)?.trim();
            let (top, top_name) = open.pop()?;
            if name != top_name {
                return None;
            }
            let e = out.get_mut(top)?;
            let start = e.head_end.checked_add(1)?;
            e.content = Some((start, lt));
            i = lt + 2 + gt + 1;
            continue;
        }
        let (name, raw, head_end, empty) = start_tag(text, lt)?;
        let index = out.len();
        let parent = open.last().map(|(p, _)| *p);
        let decls: Vec<(String, String)> = raw
            .iter()
            .filter_map(|(a, (s, e))| {
                let prefix = if a == "xmlns" { "" } else { a.strip_prefix("xmlns:")? };
                Some((prefix.to_string(), text.get(*s..*e)?.to_string()))
            })
            .collect();
        out.push(Element {
            ns: None,
            prefix: String::new(),
            local: String::new(),
            parent,
            attrs: Vec::new(),
            decls,
            head_end,
            content: None,
            children: Vec::new(),
            other_markup: false,
        });
        let split = |q: &str| match q.split_once(':') {
            Some((p, l)) => (p.to_string(), l.to_string()),
            None => (String::new(), q.to_string()),
        };
        let (prefix, local) = split(&name);
        let ns = namespace(&out, Some(index), &prefix);
        if !prefix.is_empty() && ns.is_none() {
            return None;
        }
        let mut attrs = Vec::new();
        for (a, value) in raw {
            let decl = a == "xmlns" || a.starts_with("xmlns:");
            let (p, l) = split(&a);
            let ans = if decl || p.is_empty() { None } else { Some(namespace(&out, Some(index), &p)?) };
            attrs.push(Attr { ns: ans, local: l, value, decl });
        }
        let e = out.get_mut(index)?;
        e.ns = ns;
        e.prefix = prefix;
        e.local = local;
        e.attrs = attrs;
        if let Some(p) = parent {
            out.get_mut(p)?.children.push(index);
        }
        if empty {
            i = head_end + 2;
        } else {
            open.push((index, name));
            i = head_end + 1;
        }
    }
    open.is_empty().then_some(out)
}

/// `text` with the amount of its profile reference set to `amount` (the field's text, a fraction: `0.4`), or `None`
/// when the reference's own amount can't be found and set for sure (see the module doc).
pub(super) fn with_look_amount(text: &str, amount: &str) -> Option<String> {
    if amount.is_empty() || !amount.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')) {
        return None;
    }
    let els = elements(text)?;
    let is = |e: &Element, uri: &str, local: &str| e.ns.as_deref() == Some(uri) && e.local == local;
    let attr_is = |a: &Attr, uri: &str, local: &str| !a.decl && a.ns.as_deref() == Some(uri) && a.local == local;
    // the one reference, a property of a description of the packet
    if els.iter().any(|e| e.attrs.iter().any(|a| attr_is(a, CRS_NS, "Look"))) {
        return None;
    }
    let mut looks = els.iter().enumerate().filter(|(_, e)| is(e, CRS_NS, "Look"));
    let (look_at, look) = looks.next()?;
    if looks.next().is_some() {
        return None;
    }
    let description = els.get(look.parent?)?;
    if !is(description, RDF_NS, "Description") || !els.get(description.parent?).is_some_and(|r| is(r, RDF_NS, "RDF")) {
        return None;
    }
    // its struct: the reference's own description, or the reference itself (members as its attributes or, with
    // `rdf:parseType="Resource"`, its children)
    let parse_type: Vec<&str> =
        look.attrs.iter().filter(|a| attr_is(a, RDF_NS, "parseType")).filter_map(|a| text.get(a.value.0..a.value.1)).collect();
    let resource = match parse_type.as_slice() {
        [] => false,
        ["Resource"] => true,
        // (a literal or a collection is no struct)
        _ => return None,
    };
    let struct_at = match look.children.as_slice() {
        [only] if els.get(*only).is_some_and(|d| is(d, RDF_NS, "Description")) && !resource => *only,
        [] => look_at,
        _ if resource => look_at,
        _ => return None,
    };
    let node = els.get(struct_at)?;
    let in_attrs: Vec<&Attr> = node.attrs.iter().filter(|a| attr_is(a, CRS_NS, "Amount")).collect();
    let in_children: Vec<&Element> = node.children.iter().filter_map(|c| els.get(*c)).filter(|c| is(c, CRS_NS, "Amount")).collect();
    // the byte range to replace and what goes there
    let (start, end, put) = match (in_attrs.as_slice(), in_children.as_slice()) {
        ([a], []) => (a.value.0, a.value.1, amount.to_string()),
        ([], [e]) => {
            // a plain number, nothing else in it
            let (s, end) = e.content?;
            let plain = text.get(s..end)?.trim().parse::<f64>().is_ok_and(f64::is_finite);
            if !plain || !e.children.is_empty() || e.other_markup || e.attrs.iter().any(|a| !a.decl && !attr_is(a, XML_NS, "lang")) {
                return None;
            }
            (s, end, amount.to_string())
        }
        ([], []) if resource => {
            // a `parseType` struct takes no attributes: a new first member, in the prefix the reference itself is
            // written with (so in the same namespace), on a line of its own when the members are
            let (s, end) = node.content?;
            let content = text.get(s..end)?;
            let lead = content.get(..content.len() - content.trim_start_matches(|c: char| c.is_ascii_whitespace()).len())?;
            let q = if node.prefix.is_empty() { String::new() } else { format!("{}:", node.prefix) };
            (s, s, format!("{lead}<{q}Amount>{amount}</{q}Amount>"))
        }
        ([], []) => {
            // a new attribute on the struct's description, in place of the blanks before its `/>` or `>`
            let prefix = prefix_of(&els, struct_at, CRS_NS)?;
            let start = text.get(..node.head_end)?.trim_end_matches(|c: char| c.is_ascii_whitespace()).len();
            (start, node.head_end, format!(" {prefix}:Amount=\"{amount}\""))
        }
        _ => return None,
    };
    Some(format!("{}{put}{}", text.get(..start)?, text.get(end..)?))
}

#[cfg(test)]
mod tests {
    use super::with_look_amount;

    fn amount_of(text: &str) -> Option<f64> {
        crate::profile_refs::look_ref(&lightcraft_meta::parse_xmp(text).unwrap().properties).and_then(|l| l["amount"].as_f64())
    }

    fn packet(look: &str) -> String {
        format!(
            r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:c="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+0.50">
   {look}
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#
        )
    }

    const PARAMETERS: &str = r#"<crs:Parameters><rdf:Description crs:Amount="0.9" crs:Version="15.0"><crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li></rdf:Seq></crs:ToneCurvePV2012></rdf:Description></crs:Parameters>"#;

    /// Only the reference's own amount changes, in whichever form and prefix the file has it; the amount inside
    /// `crs:Parameters` and every other byte stay.
    #[test]
    fn sets_the_references_own_amount_in_every_form() {
        let forms = [
            format!(r#"<crs:Look><rdf:Description crs:Name="A" crs:Amount="1.0" crs:UUID="AA">{PARAMETERS}</rdf:Description></crs:Look>"#),
            format!(r#"<crs:Look><rdf:Description crs:Name="A"><crs:Amount> 1.0 </crs:Amount>{PARAMETERS}</rdf:Description></crs:Look>"#),
            format!(r#"<c:Look rdf:parseType="Resource"><c:Name>A</c:Name><c:Amount>1</c:Amount>{PARAMETERS}</c:Look>"#),
            format!(r#"<c:Look><rdf:Description c:Name="A" c:Amount='1'>{PARAMETERS}</rdf:Description></c:Look>"#),
            format!(r#"<crs:Look><rdf:Description crs:Name="A">{PARAMETERS}</rdf:Description></crs:Look>"#),
            r#"<crs:Look crs:Name="A" crs:Amount="1"/>"#.to_string(),
            // a `parseType` struct without an amount: given one, in the reference's own prefix
            format!(r#"<c:Look rdf:parseType="Resource"><c:Name>A</c:Name><c:UUID>AA</c:UUID>{PARAMETERS}</c:Look>"#),
            format!("<crs:Look rdf:parseType=\"Resource\">\n    <crs:Name>A</crs:Name>\n    {PARAMETERS}\n   </crs:Look>"),
        ];
        for look in forms {
            let before = packet(&look);
            let after = with_look_amount(&before, "0.4").unwrap_or_else(|| panic!("not set in {look}"));
            assert!(amount_of(&after).is_some_and(|a| (a - 40.0).abs() < 1e-9), "{after}");
            assert!(!look.contains("Parameters") || after.contains(PARAMETERS), "the parameters stay: {after}");
            assert!(after.len() < before.len() + 40, "nothing else is added: {after}");
            if look.contains("parseType") && !look.contains("Amount>1") {
                let prefix = if look.starts_with("<c:") { "c" } else { "crs" };
                // its first member, on a line of its own when the others are, and everything else as it was
                let lead = if look.contains('\n') { "\n    " } else { "" };
                assert_eq!(after.replacen(&format!("{lead}<{prefix}:Amount>0.4</{prefix}:Amount>"), "", 1), before, "in the reference's prefix");
            }
            let parsed = lightcraft_meta::parse_xmp(&after).unwrap().properties;
            assert_eq!(parsed.get("crs:Exposure2012"), lightcraft_meta::parse_xmp(&before).unwrap().properties.get("crs:Exposure2012"));
        }
    }

    /// Text whose reference can't be told for sure is left to the caller, which replaces the reference.
    #[test]
    fn refuses_what_it_cannot_tell_for_sure() {
        for look in [
            // two amounts, two references, an amount that is not a number, an empty parseType struct, a literal
            r#"<crs:Look><rdf:Description crs:Name="A" crs:Amount="1"><crs:Amount>1</crs:Amount></rdf:Description></crs:Look>"#,
            r#"<crs:Look><rdf:Description crs:Name="A" crs:Amount="1"/></crs:Look><c:Look><rdf:Description c:Name="B"/></c:Look>"#,
            r#"<crs:Look><rdf:Description crs:Name="A"><crs:Amount><rdf:Alt/></crs:Amount></rdf:Description></crs:Look>"#,
            r#"<crs:Look rdf:parseType="Resource"/>"#,
            r#"<crs:Look rdf:parseType="Literal"><crs:Name>A</crs:Name></crs:Look>"#,
            // malformed
            r#"<crs:Look><rdf:Description crs:Name="A" crs:Amount="1"></crs:Look>"#,
            r#"<crs:Look><rdf:Description crs:Name="A" crs:Amount=1/></crs:Look>"#,
            r#"<crs:Look><rdf:Description crs:Name="A" q:Amount="1"/></crs:Look>"#,
        ] {
            assert_eq!(with_look_amount(&packet(look), "0.4"), None, "{look}");
        }
        assert_eq!(with_look_amount(&format!("<!DOCTYPE x>{}", packet(r#"<crs:Look crs:Name="A" crs:Amount="1"/>"#)), "0.4"), None);
        assert_eq!(with_look_amount(&packet(r#"<crs:Look crs:Name="A" crs:Amount="1"/>"#), "0.4\"/><x"), None);
    }
}
