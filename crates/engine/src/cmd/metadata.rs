//! Metadata presets: named sets of descriptive fields (copyright, creator, place, keywords…)
//! applied to photos in one step or to every import (Settings → Import). Saved with the library.

use lightcraft_catalog::{CopyrightStatus, Meta};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// URL schemes accepted in metadata URL fields (`copyrightUrl` and any later URL-valued fields,
/// issue #5198).
pub const ALLOWED_URL_SCHEMES: &[&str] = &["http", "https"];

/// Maximum length in bytes of a metadata URL (issue #5198).
pub const MAX_URL_BYTES: usize = 2048;

/// Validates a metadata URL value (`copyrightUrl`, issue #5198).
///
/// Accepts an empty (or whitespace-only, without control characters) string to clear the field, or
/// a URL whose scheme is in [`ALLOWED_URL_SCHEMES`] (case-insensitive) with a non-empty host (a
/// valid IPv6 address when bracketed), no control characters or internal whitespace, and at most
/// [`MAX_URL_BYTES`] bytes after trimming. Returns the trimmed URL on success.
pub fn validate_url(s: &str) -> std::result::Result<&str, &'static str> {
    // Trim first: an XMP packet may wrap the value in a line break and indentation.
    let url = s.trim();
    if url.chars().any(char::is_control) {
        return Err("must not contain control characters");
    }
    if url.is_empty() {
        return Ok("");
    }
    if url.len() > MAX_URL_BYTES {
        return Err("must be at most 2048 bytes");
    }
    if url.chars().any(char::is_whitespace) {
        return Err("must not contain whitespace");
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err("must start with http:// or https://");
    };
    if !ALLOWED_URL_SCHEMES.iter().any(|allowed| scheme.eq_ignore_ascii_case(allowed)) {
        return Err("must start with http:// or https://");
    }
    // Authority ends before the path, query, fragment, or a backslash (which WHATWG URL parsers
    // treat as a path separator for http/https).
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let hostport = authority.split_once('@').map_or(authority, |(_, hp)| hp);
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return Err("must have a non-empty host");
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("must have a valid IPv6 host");
        }
        let port = match after {
            "" => None,
            p => match p.strip_prefix(':') {
                Some(digits) => Some(digits),
                None => return Err("must have a non-empty host"),
            },
        };
        (host, port)
    } else {
        hostport.split_once(':').map_or((hostport, None), |(h, p)| (h, Some(p)))
    };
    if host.is_empty() || host.contains('@') || host.contains('[') || host.contains(']') {
        return Err("must have a non-empty host");
    }
    if !hostport.starts_with('[') && !is_valid_reg_name(host) {
        return Err("must have a valid host");
    }
    // An empty port means the scheme's default; a nonempty one must be digits that fit in u16.
    if let Some(p) = port
        && !p.is_empty()
        && (!p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err())
    {
        return Err("must have a valid port");
    }
    Ok(url)
}

/// WHATWG forbidden domain code points (forbidden host code points plus C0 controls, `%`, and DEL).
const fn is_forbidden_host_byte(b: u8) -> bool {
    matches!(b, 0..=0x20 | 0x7f | b'#' | b'%' | b'/' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'^' | b'|')
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// An unbracketed host: every `%` must be a valid `%XX` escape, percent-decoded bytes must be
/// valid UTF-8 with no WHATWG forbidden domain code points, and a decoded host that ends in a
/// number (WHATWG rule) must be a valid WHATWG IPv4 address.
fn is_valid_reg_name(host: &str) -> bool {
    let b = host.as_bytes();
    let mut decoded = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let byte = if b[i] == b'%' {
            let Some(&[hi, lo]) = b.get(i + 1..i + 3) else {
                return false;
            };
            let (Some(hi), Some(lo)) = (hex_val(hi), hex_val(lo)) else {
                return false;
            };
            i += 3;
            (hi << 4) | lo
        } else {
            let raw = b[i];
            i += 1;
            raw
        };
        if is_forbidden_host_byte(byte) {
            return false;
        }
        decoded.push(byte);
    }
    let Ok(decoded) = std::str::from_utf8(&decoded) else {
        return false;
    };
    !ends_in_number(decoded) || is_valid_ipv4(decoded)
}

/// WHATWG "ends in a number" check on a percent-decoded host.
fn ends_in_number(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let Some(&last) = parts.last() else {
        return false;
    };
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")).is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// WHATWG IPv4 number parser: decimal, octal (leading `0`), or hex (`0x`/`0X`; `0x` alone is 0).
/// Guards against overflow on long digit strings.
fn parse_ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (radix, digits): (u64, &str) = if let Some(rest) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        (16, rest)
    } else if let Some(rest) = part.strip_prefix('0').filter(|r| !r.is_empty()) {
        (8, rest)
    } else {
        (10, part)
    };
    let mut n: u64 = 0;
    for b in digits.bytes() {
        let d = match radix {
            8 => matches!(b, b'0'..=b'7').then(|| u64::from(b - b'0')),
            10 => b.is_ascii_digit().then(|| u64::from(b - b'0')),
            16 => hex_val(b).map(u64::from),
            _ => None,
        }?;
        n = n.checked_mul(radix)?.checked_add(d)?;
    }
    Some(n)
}

/// WHATWG IPv4 address validator on a percent-decoded host.
fn is_valid_ipv4(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    let Some((last, init)) = parts.split_last() else {
        return false;
    };
    for part in init {
        if !parse_ipv4_number(part).is_some_and(|n| n <= 255) {
            return false;
        }
    }
    let max_last = 1u64 << (8 * (5 - parts.len()));
    parse_ipv4_number(last).is_some_and(|n| n < max_last)
}

/// Returns the trimmed URL when `s` is a valid non-empty metadata URL, or `None` when empty or
/// invalid (defense in depth when writing sidecars and exports, issue #5198).
pub fn valid_non_empty_url(s: &str) -> Option<&str> {
    validate_url(s).ok().filter(|u| !u.is_empty())
}

/// The fields a metadata preset can hold (photo.setMeta names).
pub const FIELDS: &[&str] = &[
    "title",
    "caption",
    "copyright",
    "copyrightStatus",
    "usageTerms",
    "copyrightUrl",
    "creator",
    "location",
    "city",
    "state",
    "country",
    "countryCode",
    "keywords",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataPreset {
    pub name: String,
    /// photo.setMeta fields; `keywords` are added, not replaced.
    pub fields: Value,
}

fn text_field<'a>(m: &'a mut Meta, k: &str) -> Option<&'a mut String> {
    Some(match k {
        "title" => &mut m.title,
        "caption" => &mut m.caption,
        "copyright" => &mut m.copyright,
        "usageTerms" => &mut m.usage_terms,
        "creator" => &mut m.creator,
        "location" => &mut m.location,
        "city" => &mut m.city,
        "state" => &mut m.state,
        "country" => &mut m.country,
        "countryCode" => &mut m.country_code,
        _ => return None,
    })
}

/// Whether preset `fields` includes a `copyrightUrl` entry (setting or clearing it).
pub fn sets_copyright_url(fields: &Value) -> bool {
    fields.as_object().is_some_and(|o| o.contains_key("copyrightUrl"))
}

/// Apply preset `fields` to `m`: text fields replace, keywords are added.
pub fn apply_to(m: &mut Meta, fields: &Value) {
    for (k, v) in fields.as_object().into_iter().flatten() {
        if k == "copyrightStatus" {
            if let Some(st) = v.as_str().and_then(CopyrightStatus::parse) {
                m.copyright_status = st;
            }
        } else if k == "copyrightUrl" {
            // Stored presets from before #5198 may hold an unsafe URL; drop it without failing import.
            // The preset meant to replace the URL, so a rejected one clears it rather than keeping the
            // URL read from the file or a sidecar, which a later export would pass on.
            match v.as_str().map(validate_url) {
                Some(Ok(clean)) => m.copyright_url = clean.to_string(),
                Some(Err(why)) => {
                    log::warn!("metadata preset: dropping invalid copyrightUrl ({why})");
                    m.copyright_url.clear();
                }
                None => {
                    log::warn!("metadata preset: dropping non-string copyrightUrl");
                    m.copyright_url.clear();
                }
            }
        } else if k == "keywords" {
            for kw in v.as_array().into_iter().flatten().filter_map(Value::as_str) {
                if !m.keywords.iter().any(|x| x.eq_ignore_ascii_case(kw)) {
                    m.keywords.push(kw.to_string());
                }
            }
        } else if k == "countryCode" {
            if let Some(cc) = v.as_str().and_then(Meta::country_code_of) {
                m.country_code = cc;
            }
        } else if let (Some(f), Some(t)) = (text_field(m, k), v.as_str()) {
            *f = t.to_string();
        }
    }
}

/// Refuses preset `fields` whose keywords hold a new name the library cannot take
/// (`Catalog::check_keyword_name`).
pub fn check_keywords(s: &Session, fields: &Value, command: &str) -> Result<()> {
    for kw in fields.get("keywords").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        s.catalog.check_keyword_name(kw).map_err(|e| bad(command, e.to_string()))?;
    }
    Ok(())
}

fn list(s: &Session) -> Value {
    json!(s.metadata_presets)
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.savePreset";
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    let fields = match p.get("fields") {
        Some(Value::Object(o)) => {
            if let Some(k) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
                return Err(bad(C, format!("unknown field `{k}` ({})", FIELDS.join(", "))));
            }
            if let Some(v) = o.get("copyrightStatus").filter(|v| v.as_str().and_then(CopyrightStatus::parse).is_none()) {
                return Err(bad(C, format!("copyrightStatus {v}: unknown, copyrighted or publicDomain")));
            }
            if let Some(v) = o.get("countryCode").filter(|v| v.as_str().and_then(Meta::country_code_of).is_none()) {
                return Err(bad(C, format!("countryCode {v}: two letters (ISO 3166-1, e.g. FR)")));
            }
            let mut o = o.clone();
            if let Some(v) = o.get("copyrightUrl") {
                // Only http(s) URLs or empty are allowed in metadata presets (#5198).
                let raw = v.as_str().ok_or_else(|| bad(C, "copyrightUrl must be a string"))?;
                let clean = validate_url(raw).map_err(|why| bad(C, format!("copyrightUrl: {why}")))?.to_string();
                o.insert("copyrightUrl".into(), Value::String(clean));
            }
            Value::Object(o)
        }
        Some(_) => return Err(bad(C, "`fields` must be an object")),
        // from the active photo: its non-empty fields among `only` (default: copyright, creator, place)
        None => {
            let id = s.active().ok_or_else(|| bad(C, "no `fields` and no active photo"))?;
            let mut m = s.catalog.photo(id).ok_or_else(|| bad(C, "no photo"))?.meta.clone();
            let only: Vec<String> = p
                .get("only")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_else(|| {
                    ["copyright", "copyrightStatus", "usageTerms", "copyrightUrl", "creator", "location", "city", "state", "country", "countryCode"]
                        .map(String::from)
                        .to_vec()
                });
            let mut o = Map::new();
            for k in only.iter().filter(|k| FIELDS.contains(&k.as_str())) {
                if k == "keywords" {
                    if !m.keywords.is_empty() {
                        o.insert(k.clone(), json!(m.keywords));
                    }
                } else if k == "copyrightStatus" {
                    if !m.copyright_status.is_unknown() {
                        o.insert(k.clone(), json!(m.copyright_status.id()));
                    }
                } else if k == "copyrightUrl" {
                    if !m.copyright_url.trim().is_empty() {
                        // Refuse carrying an invalid legacy copyrightUrl into a saved preset (#5198).
                        let clean = validate_url(&m.copyright_url).map_err(|why| bad(C, format!("copyrightUrl: {why}")))?;
                        o.insert(k.clone(), json!(clean));
                    }
                } else if let Some(v) = text_field(&mut m, k).filter(|v| !v.trim().is_empty()) {
                    o.insert(k.clone(), json!(v.clone()));
                }
            }
            Value::Object(o)
        }
    };
    check_keywords(s, &fields, C)?;
    let preset = MetadataPreset { name: name.clone(), fields };
    match s.metadata_presets.iter_mut().find(|m| m.name.eq_ignore_ascii_case(&name)) {
        Some(m) => *m = preset,
        None => s.metadata_presets.push(preset),
    }
    s.save_prefs()?;
    Ok(list(s))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.deletePreset";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    let n = s.metadata_presets.len();
    s.metadata_presets.retain(|m| !m.name.eq_ignore_ascii_case(name));
    if s.metadata_presets.len() == n {
        return Err(bad(C, format!("no metadata preset `{name}`")));
    }
    if s.import_defaults.metadata_preset.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(name)) {
        s.import_defaults.metadata_preset = None;
    }
    s.save_prefs()?;
    Ok(list(s))
}

/// photo.setMeta with the preset's fields (keywords added) on `ids` / the selection.
fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.applyPreset";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    let preset = s
        .metadata_presets
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(name))
        .cloned()
        .ok_or_else(|| bad(C, format!("no metadata preset `{name}`")))?;
    let mut params = Map::new();
    for (k, v) in preset.fields.as_object().into_iter().flatten() {
        params.insert(if k == "keywords" { "addKeywords".into() } else { k.clone() }, v.clone());
    }
    if let Some(ids) = p.get("ids") {
        params.insert("ids".into(), ids.clone());
    }
    s.execute("photo.setMeta", &Value::Object(params))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "metadata.presets", "Metadata Presets", [], None, "{} → [{name, fields}]", always, |s, _| Ok(list(s))),
        cmd!(
            "metadata.savePreset",
            "Save Metadata Preset",
            [],
            None,
            "{name, fields?: {copyright?, copyrightStatus?: unknown|copyrighted|publicDomain, usageTerms?, copyrightUrl?, creator?, title?, caption?, location?, city?, state?, country?, countryCode?, keywords?: [..]}, only?: [field] (from the active photo when `fields` is absent; default the copyright fields, creator, place)} — adds or replaces",
            always,
            save
        ),
        cmd!("metadata.deletePreset", "Delete Metadata Preset", [], None, "{name}", always, delete),
        cmd!(
            "metadata.applyPreset",
            "Apply Metadata Preset",
            [],
            None,
            "{name, ids?} — text fields replace, keywords are added; one undo step",
            always,
            apply
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_url_accepts_encoded_and_non_ascii_hosts_and_ipv4_forms() {
        for url in [
            "https://ex%41mple.org/",
            "https://bücher.example/rights",
            "https://例え.jp/rights",
            "https://b%C3%BCcher.example/rights",
            "https://127.1/rights",
            "https://0x7f.1/rights",
            "https://1.2.3.4./rights",
            "https://1.2.3.4/rights",
            "https://0177.0.0.1/rights",
            "https://0x/rights",
            "https://4294967295/rights",
            "https://1.2.65535/rights",
            "https://0x.example.com/rights",
        ] {
            assert_eq!(validate_url(url), Ok(url));
        }
    }

    #[test]
    fn validate_url_accepts_http_https_and_empty() {
        assert_eq!(validate_url(""), Ok(""));
        assert_eq!(validate_url("   "), Ok(""));
        assert_eq!(validate_url("https://example.com/rights?a=1&b=2#top"), Ok("https://example.com/rights?a=1&b=2#top"));
        assert_eq!(validate_url("http://example.com"), Ok("http://example.com"));
        assert_eq!(validate_url("HTTPS://EXAMPLE.COM/license"), Ok("HTTPS://EXAMPLE.COM/license"));
        assert_eq!(validate_url("  Http://example.com:8080/rights  "), Ok("Http://example.com:8080/rights"));
        assert_eq!(validate_url("http://[::1]:8080/rights"), Ok("http://[::1]:8080/rights"));
        assert_eq!(validate_url("https://[::1]:8080/rights"), Ok("https://[::1]:8080/rights"));
        assert_eq!(validate_url("https://example.com:65535/rights"), Ok("https://example.com:65535/rights"));
        assert_eq!(validate_url("https://[::1]:65535/rights"), Ok("https://[::1]:65535/rights"));
        assert_eq!(validate_url("https://[2001:db8::1]/rights"), Ok("https://[2001:db8::1]/rights"));
        assert_eq!(validate_url("https://ex%41mple.com/rights"), Ok("https://ex%41mple.com/rights"));
        assert_eq!(validate_url("https://sub%2d1%2eex%41mple.com/rights"), Ok("https://sub%2d1%2eex%41mple.com/rights"));
        assert_eq!(validate_url("https://sub-1.example.co.uk:443/rights"), Ok("https://sub-1.example.co.uk:443/rights"));
        let prefix = "https://example.com/";
        let exact = format!("{prefix}{}", "a".repeat(MAX_URL_BYTES - prefix.len()));
        assert_eq!(exact.len(), MAX_URL_BYTES);
        assert_eq!(validate_url(&exact), Ok(exact.as_str()));
        assert_eq!(valid_non_empty_url(""), None);
        assert_eq!(valid_non_empty_url("   "), None);
        assert_eq!(valid_non_empty_url("  https://example.com/rights  "), Some("https://example.com/rights"));
    }

    #[test]
    fn validate_url_rejects_unsafe_or_malformed_values() {
        let prefix = "https://example.com/";
        let too_long = format!("{prefix}{}", "a".repeat(MAX_URL_BYTES + 1 - prefix.len()));
        for bad in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "javascript://comment%0aalert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "ftp://example.com/rights",
            "example.com/rights",
            "//example.com/rights",
            "http://",
            "https://",
            "https:///path",
            "https://?query=1",
            "https://#frag",
            "https://\\evil.com",
            "https://:8080/path",
            "https://user@",
            "https://[]/",
            "https://[garbage]/rights",
            "https://[127.0.0.1]/rights",
            "https://[::1%25eth0]/rights",
            "https://[::1",
            "https://[::1]extra",
            "https://example.com:abc",
            "https://example.com:65536/rights",
            "https://example.com:99999/rights",
            "https://[::1]:65536/rights",
            "https://example.com/a b",
            "https://example.com/a\tb",
            "https://example.com/a\nb",
            "https://exa\r\nmple.com",
            "https://example.com/\0",
            "https://exa<mple.com/rights",
            "https://exa>mple.com",
            "https://exa|mple.com",
            "https://exa^mple.com",
            "https://exa%3Cmple.com/rights",
            "https://exa%3cmple.com/rights",
            "https://exa%20mple.com/rights",
            "https://exa%2Fmple.com/rights",
            "https://exa%40mple.com/rights",
            "https://exa%00mple.com/rights",
            "https://exa%7Fmple.com/rights",
            "https://exa%25mple.com/rights",
            "https://exa%G1mple.com/rights",
            "https://exa%zzmple.com",
            "https://example.com%4",
            "https://example.com%",
            "https://exa\u{7f}mple.com",
            "https://%FF/rights",
            "https://ex%80mple.org/rights",
            "https://%C0%AF/rights",
            "https://256.1.1.1/rights",
            "https://1.2.3.256/rights",
            "https://1.2.65536/rights",
            "https://1.16777216/rights",
            "https://4294967296/rights",
            "https://1.2.3.4.5/rights",
            "https://1..2/rights",
            "https://09.1.1.1/rights",
            "https://1.2.3.09/rights",
            "https://foo.0x/rights",
            "https://foo.0X1/rights",
            "https://foo.123/rights",
            "https://256%2e1.1.1/rights",
            "https://99999999999999999999999999999999999999/rights",
            "https://0x100000000000000000000000000000000/rights",
            "https://07777777777777777777777777777777777777/rights",
            "https://1.2.3.999999999999999999999999999999/rights",
            "https://999999999999999999999999999999.1/rights",
            too_long.as_str(),
        ] {
            assert!(validate_url(bad).is_err(), "expected rejection for {bad:?}");
            assert_eq!(valid_non_empty_url(bad), None, "expected None for {bad:?}");
        }
        assert_eq!(validate_url("\n    https://example.com\r\n  "), Ok("https://example.com"), "surrounding line breaks are trimmed");
    }

    #[test]
    fn apply_to_drops_invalid_copyright_url_and_keeps_other_fields() {
        let mut m = Meta::default();
        apply_to(&mut m, &json!({"copyright": "© Studio", "copyrightUrl": "javascript:alert(1)"}));
        assert_eq!(m.copyright, "© Studio");
        assert!(m.copyright_url.is_empty());

        apply_to(&mut m, &json!({"copyrightUrl": "  https://example.com/rights  "}));
        assert_eq!(m.copyright_url, "https://example.com/rights");

        apply_to(&mut m, &json!({"copyrightUrl": ""}));
        assert!(m.copyright_url.is_empty());

        // A rejected replacement clears the URL already there (read from the file or a sidecar).
        for rejected in [json!("ftp://example.com/rights"), json!(5)] {
            m.copyright_url = "https://example.com/source".into();
            apply_to(&mut m, &json!({ "copyrightUrl": rejected }));
            assert!(m.copyright_url.is_empty(), "a rejected preset URL {rejected} must not leave the source URL in place");
        }
        m.copyright_url = "https://example.com/source".into();
        apply_to(&mut m, &json!({"copyright": "© Studio"}));
        assert_eq!(m.copyright_url, "https://example.com/source", "a preset without copyrightUrl keeps it");
    }
}
