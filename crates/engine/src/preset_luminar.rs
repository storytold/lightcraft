//! Luminar looks: `.lmp` files and `.mplumpack` collections.
//!
//! An `.lmp` look is an Apple XML property list: a dict whose `AdjustmentLayers` array holds layers
//! (`Identifier`, `Enabled`, `Amount` = opacity 0..1, `BlendModeIdentifier`, optional nested
//! `Sublayers.AdjustmentLayers`), each with `Effects` (`Identifier` such as
//! `MIPLDevelopCommonEffectID`, and `Parameters`: name → `{Value: number}`; parameters at their
//! default are left out). Newer looks may be a macOS bundle directory `Name.lmp/Contents/preset.lmp`
//! (plus `Info.plist` and LUT resources). An `.mplumpack` is a zip of `.lmp` files with a
//! `PresetsInfo.plist` (`GroupName`) and icons.
//!
//! The look's sliders with a clear counterpart become `crs:` fields (mapped by [`crate::crs`]);
//! everything else (AI tools, Orton, glow, LUTs…) is reported as unmapped. Sliders are on a
//! −100..100 scale; Exposure is read as ±100 ↔ ±4 EV. Layer opacity scales additive sliders.
//!
//! Written from black-box inspection of freely distributed looks and the public property-list
//! format; no Skylum code or look content was used.

use std::collections::BTreeMap;
use std::path::Path;

use crate::crs::Props;
use crate::preset_import::{Imported, MAX_ZIP_ENTRY, MAX_ZIP_TOTAL, ZipFiles, build, group_from_dir, read_zip_files_spending};

// ----------------------------------------------------------------------------- property lists

/// A value of an XML property list.
#[derive(Clone, Debug, PartialEq)]
pub enum Plist {
    Dict(Vec<(String, Plist)>),
    Array(Vec<Plist>),
    Str(String),
    Num(f64),
    Bool(bool),
    /// `<data>` (base64; not decoded)
    Data,
}

impl Plist {
    pub fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Plist::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            Plist::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn array(&self) -> &[Plist] {
        match self {
            Plist::Array(a) => a,
            _ => &[],
        }
    }
}

/// Parse XML through the shared bounded codec; binary presets remain unsupported.
pub fn parse_plist(bytes: &[u8]) -> Result<Plist, String> {
    if bytes.starts_with(b"bplist") {
        return Err("binary property lists are not supported".into());
    }
    // The existing wrapped-plist limit counts the <plist> wrapper and root value.
    // ZIP expansion remains charged separately by preset_import before this parser runs.
    let limits = craft_plist::Limits {
        max_input_bytes: MAX_ZIP_ENTRY,
        max_expanded_bytes: MAX_ZIP_ENTRY.saturating_mul(2),
        max_depth: 62,
        ..craft_plist::Limits::default()
    };
    let value =
        craft_plist::parse_xml_with_options(bytes, limits, craft_plist::XmlOptions { trim_date_text: false }).map_err(|error| match error {
            craft_plist::FormatError::TooLarge(_) => format!("property list: nested too deeply or exceeds resource limits: {error}"),
            _ => format!("property list: {error}"),
        })?;
    map_plist(value)
}

// Luminar mapping deliberately keeps its existing value policy: dates are strings, integer
// settings are f64, and data is a presence marker rather than an app-owned binary payload.
fn map_plist(value: craft_plist::Value) -> Result<Plist, String> {
    use craft_plist::{DateValue, Value};
    Ok(match value {
        Value::Dict(entries) => {
            Plist::Dict(entries.into_iter().map(|(key, value)| map_plist(value).map(|value| (key, value))).collect::<Result<_, _>>()?)
        }
        Value::Array(values) => Plist::Array(values.into_iter().map(map_plist).collect::<Result<_, _>>()?),
        Value::String(value) | Value::Date(DateValue::Text(value)) => Plist::Str(value),
        Value::Integer(value) => Plist::Num(value as f64),
        Value::Real(value) => Plist::Num(value),
        Value::Bool(value) => Plist::Bool(value),
        Value::Data(_) => Plist::Data,
        _ => return Err("property list: unsupported XML value".into()),
    })
}

// ------------------------------------------------------------------------------------ mapping

/// Luminar's colour bands (`h`/`s`/`l` + band in the HSL tool) — the same eight as `crs:`.
const BANDS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

/// Effects whose parameters carry the basic tone / colour sliders under their own names.
const BASIC: &[&str] = &[
    "MIPLDevelopCommonEffectID",
    "MIPLExposureEffect",
    "MIPLContrastEffect",
    "MIPLHighlightsEffect",
    "MIPLBlackWhiteEffect",
    "MIPLWhiteBalanceEffect",
    "MIPLSaturationEffect",
    "MIPLVibranceEffect",
    "MIPLClarityEffect",
];

/// How one Luminar slider maps: the `crs:` field, a scale, whether it adds up across layers
/// (and fades with layer opacity), and its clamp range.
struct Target {
    crs: String,
    scale: f64,
    additive: bool,
    range: (f64, f64),
}

fn target(effect: &str, param: &str, value: f64) -> Option<Target> {
    let t = |crs: &str, scale: f64, additive: bool, range: (f64, f64)| Some(Target { crs: crs.to_string(), scale, additive, range });
    let pm = (-100.0, 100.0);
    if BASIC.contains(&effect) {
        return match param {
            "Exposure" => t("Exposure2012", 4.0 / 100.0, true, (-5.0, 5.0)),
            "Contrast" => t("Contrast2012", 1.0, true, pm),
            "Highlights" => t("Highlights2012", 1.0, true, pm),
            "Shadows" => t("Shadows2012", 1.0, true, pm),
            "Whites" => t("Whites2012", 1.0, true, pm),
            "Blacks" => t("Blacks2012", 1.0, true, pm),
            // an absolute colour temperature (raw develop) vs. a relative shift
            "Temperature" if value.abs() > 1000.0 => t("Temperature", 1.0, false, (2000.0, 50000.0)),
            "Temperature" => t("IncrementalTemperature", 1.0, true, pm),
            "Tint" => t("IncrementalTint", 1.0, true, pm),
            "Saturation" => t("Saturation", 1.0, true, pm),
            "Vibrance" => t("Vibrance", 1.0, true, pm),
            "Clarity" => t("Clarity2012", 1.0, true, pm),
            "Dehaze" => t("Dehaze", 1.0, true, pm),
            _ => None,
        };
    }
    match (effect, param) {
        ("MIPLAIStructureEffect" | "MIPLStructureEffect", "Amount") => t("Clarity2012", 1.0, true, pm),
        ("MIPLDehazeEffect", "Amount") => t("Dehaze", 1.0, true, pm),
        ("MIPLVignetteEffect", "Amount") => t("PostCropVignetteAmount", 1.0, true, pm),
        ("MIPLVignetteEffect", "Vignette Size" | "Size") => t("PostCropVignetteMidpoint", 1.0, false, (0.0, 100.0)),
        ("MIPLGrainNewEffect" | "MIPLGrainEffect", "Amount") => t("GrainAmount", 1.0, true, (0.0, 100.0)),
        ("MIPLChannelsEffect" | "MIPLHSLEffect", _) => {
            let (kind, band) = param.split_at(param.char_indices().nth(1).map_or(param.len(), |(i, _)| i));
            let field = match kind {
                "h" => "HueAdjustment",
                "s" => "SaturationAdjustment",
                "l" => "LuminanceAdjustment",
                _ => return None,
            };
            BANDS.contains(&band).then(|| Target { crs: format!("{field}{band}"), scale: 1.0, additive: true, range: pm })
        }
        _ => None,
    }
}

/// A point curve stored as `OptionalData`: a leading value, then x, y pairs in 0..1 with x
/// increasing. Anything else isn't read.
fn curve_points(param: &Plist) -> Option<Vec<(f64, f64)>> {
    let data: Vec<f64> = param.get("OptionalData")?.array().iter().map(Plist::num).collect::<Option<_>>()?;
    if data.len() < 5 || data.len().is_multiple_of(2) {
        return None;
    }
    let pts: Vec<(f64, f64)> = data[1..].chunks(2).map(|c| (c[0], c[1])).collect();
    let ok = pts.iter().all(|&(x, y)| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)) && pts.windows(2).all(|w| w[1].0 > w[0].0);
    ok.then_some(pts)
}

/// How far from a moved-in end `faded()` puts its helper points: more than the curve editor's minimum gap between
/// points (0.01), so the end has room to move on both sides.
const HELPER_GAP: f64 = 0.02;

/// The curve editor's minimum gap between points.
const POINT_GAP: f64 = 0.01;

/// How far the stored curve of a faded look may stray from the faded curve before `faded()` adds points, where the
/// new points keep `POINT_GAP` from their neighbours; and where they would not (a segment under twice `POINT_GAP`).
const FADE_TOLERANCE: f64 = 0.002;
const NARROW_TOLERANCE: f64 = 0.004;

/// The curve `pts` (sorted by x) at a layer's `opacity`: its points fade toward the identity. A curve that stops short
/// of a corner holds flat beyond its end, and that part fades too, so it is no longer flat: it gets a point of its own
/// at the corner. A point close to the end on either side keeps the bend there from reaching into the rest of the curve;
/// they sit `HELPER_GAP` from the end (less only where the room is short), and a helper that would come closer than
/// `POINT_GAP` to another point is left out, so the points can still be dragged. Where the stored curve still strays
/// from the faded one by more than `FADE_TOLERANCE` (a steep segment next to a moved-in end), points are added there;
/// in a segment under twice `POINT_GAP` wide that only happens past `NARROW_TOLERANCE`, and the new points may then sit
/// closer than `POINT_GAP`: the fade is kept over the editor's spacing.
fn faded(pts: &[(f64, f64)], opacity: f64) -> Vec<(f64, f64)> {
    use lightcraft_color::spline::MonotoneCurve;
    let curve = MonotoneCurve::new(pts);
    let target = |x: f64| x + (curve.eval(x) - x) * opacity;
    let mut xs: Vec<f64> = pts.iter().map(|p| p.0).collect();
    if let (true, [first, second, ..], [.., before, last]) = (opacity < 1.0, pts, pts) {
        let near = |room: f64| (room / 2.0).min(HELPER_GAP);
        // the corners are kept; a helper only where it leaves `POINT_GAP` to every point already there
        let mut helpers = Vec::new();
        if first.0 > 0.0 {
            xs.push(0.0);
            helpers.extend([first.0 - near(first.0), first.0 + near(second.0 - first.0)]);
        }
        if last.0 < 1.0 {
            xs.push(1.0);
            helpers.extend([last.0 - near(last.0 - before.0), last.0 + near(1.0 - last.0)]);
        }
        for x in helpers {
            if xs.iter().all(|&o| (o - x).abs() >= POINT_GAP - 1e-9) {
                xs.push(x);
            }
        }
        xs.sort_by(f64::total_cmp);
        // bisect the segments where the stored curve strays from the faded one
        for _ in 0..8 {
            let stored = MonotoneCurve::new(&xs.iter().map(|&x| (x, target(x))).collect::<Vec<_>>());
            let strays = |w: &[f64]| {
                // a segment too narrow to split and keep `POINT_GAP` is split only for a visible error
                let tolerance = if w[1] - w[0] < 2.0 * POINT_GAP { NARROW_TOLERANCE } else { FADE_TOLERANCE };
                (1..8).any(|k| {
                    let x = w[0] + (w[1] - w[0]) * f64::from(k) / 8.0;
                    (stored.eval(x) - target(x)).abs() > tolerance
                })
            };
            let split: Vec<f64> = xs.windows(2).filter(|w| w[1] - w[0] > 1e-4 && strays(w)).map(|w| (w[0] + w[1]) / 2.0).collect();
            if split.is_empty() || xs.len() + split.len() > 256 {
                break;
            }
            xs.extend(split);
            xs.sort_by(f64::total_cmp);
        }
    }
    xs.into_iter().map(|x| (x, target(x))).collect()
}

/// `MIPLSmartContrastEffect` → `SmartContrast`.
fn short(effect: &str) -> &str {
    let e = effect.strip_prefix("MIPL").unwrap_or(effect);
    ["_v1_Effect", "EffectID", "Effect"].iter().find_map(|s| e.strip_suffix(s)).unwrap_or(e)
}

#[derive(Default)]
struct Acc {
    sums: BTreeMap<String, (f64, (f64, f64))>,
    curves: BTreeMap<String, Vec<(f64, f64)>>,
    unmapped: Vec<String>,
    /// What `unmapped` holds, for the look-up (a look names each unsupported setting once).
    seen: std::collections::HashSet<String>,
}

impl Acc {
    fn skip(&mut self, what: String) {
        if self.seen.insert(what.clone()) {
            self.unmapped.push(what);
        }
    }

    fn layers(&mut self, layers: &[Plist], weight: f64) {
        for layer in layers {
            if matches!(layer.get("Enabled"), Some(Plist::Bool(false))) {
                continue;
            }
            let opacity = weight * layer.get("Amount").and_then(Plist::num).unwrap_or(1.0).clamp(0.0, 1.0);
            if opacity <= 0.0 {
                continue;
            }
            let blend = layer.get("BlendModeIdentifier").and_then(Plist::str).unwrap_or("Normal");
            // a layer with a mask applies locally: not a global look
            let empty = |v: &Plist| {
                matches!(v, Plist::Bool(false)) || matches!(v, Plist::Dict(d) if d.is_empty()) || matches!(v, Plist::Array(a) if a.is_empty())
            };
            let masked = matches!(layer, Plist::Dict(m) if m.iter().any(|(k, v)| k.to_ascii_lowercase().contains("mask") && !empty(v)));
            let literal = blend.eq_ignore_ascii_case("normal") && !masked;
            let mut reported = false;
            for effect in layer.get("Effects").map(Plist::array).unwrap_or_default() {
                let id = effect.get("Identifier").and_then(Plist::str).unwrap_or("?");
                let Some(Plist::Dict(params)) = effect.get("Parameters") else { continue };
                for (name, pv) in params {
                    let value = pv.get("Value").and_then(Plist::num).or(pv.num());
                    if literal && id == "MIPLCurveEffect" {
                        let crs = match name.as_str() {
                            "RGB" => Some("ToneCurvePV2012"),
                            "Red" => Some("ToneCurvePV2012Red"),
                            "Green" => Some("ToneCurvePV2012Green"),
                            "Blue" => Some("ToneCurvePV2012Blue"),
                            _ => None,
                        };
                        if let (Some(crs), Some(pts)) = (crs, curve_points(pv))
                            && !self.curves.contains_key(crs)
                        {
                            self.curves.insert(crs.to_string(), faded(&pts, opacity));
                            continue;
                        }
                        if pv.get("OptionalData").is_some() {
                            self.skip(format!("{}.{name}", short(id)));
                        }
                        continue;
                    }
                    let Some(v) = value.filter(|v| *v != 0.0) else { continue };
                    match target(id, name, v).filter(|_| literal) {
                        Some(t) => {
                            let x = v * t.scale * if t.additive { opacity } else { 1.0 };
                            let e = self.sums.entry(t.crs).or_insert((0.0, t.range));
                            e.0 = if t.additive { e.0 + x } else { x };
                        }
                        None => {
                            reported = true;
                            self.skip(format!("{}.{name}", short(id)));
                        }
                    }
                }
            }
            if !literal && reported {
                let lid = layer.get("Identifier").and_then(Plist::str).unwrap_or("layer");
                self.skip(if masked { format!("{lid}: mask") } else { format!("{lid}: blend mode {blend}") });
            }
            if let Some(sub) = layer.get("Sublayers").and_then(|s| s.get("AdjustmentLayers")) {
                self.layers(sub.array(), opacity);
            }
        }
    }
}

/// The name of a look stored at `path`: its file name, or the bundle's for
/// `Name.lmp/Contents/preset.lmp`.
fn look_name(path: &str) -> String {
    let p = Path::new(path);
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().to_string());
    let bundle = p.parent().filter(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Contents"))).and_then(Path::parent);
    match bundle {
        Some(b) if b.extension().is_some_and(|e| e.eq_ignore_ascii_case("lmp")) => stem(b),
        _ => stem(p),
    }
    .unwrap_or_else(|| "Look".into())
}

/// Read one Luminar look (`.lmp`) into a preset in `group` (default "Imported Presets").
pub fn read_lmp(path: &str, bytes: &[u8], group: Option<String>) -> Result<Imported, String> {
    let root = parse_plist(bytes)?;
    let layers = root.get("AdjustmentLayers").ok_or("not a Luminar look (no adjustment layers)")?;
    let mut acc = Acc::default();
    acc.layers(layers.array(), 1.0);
    let mut props = Props::new();
    for (k, (v, (lo, hi))) in &acc.sums {
        let mut v = v.clamp(*lo, *hi);
        if k == "IncrementalTemperature" {
            // Luminar's relative Temperature keeps our mired-shift scale (0.8 mired per step around
            // 6500 K); `crs:IncrementalTemperature` counts 100 K per step, so carry the Kelvin over.
            v = (crate::crs::mired_to_kelvin(v) - 6500.0) / 100.0;
        }
        props.insert(format!("crs:{k}"), vec![format!("{v}")]);
    }
    for (k, pts) in &acc.curves {
        props.insert(format!("crs:{k}"), pts.iter().map(|(x, y)| format!("{}, {}", x * 255.0, y * 255.0)).collect());
    }
    if let Some(u) = root.get("uuid").and_then(Plist::str).filter(|u| !u.trim().is_empty()) {
        props.insert("crs:UUID".into(), vec![u.trim().to_string()]);
    }
    let name = root.get("Name").and_then(Plist::str).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| look_name(path));
    match build(&props, &Default::default(), name, group, false) {
        Some(mut i) => {
            i.preset.id = i.preset.id.replacen("user.xmp.", "user.lmp.", 1);
            i.unmapped.extend(acc.unmapped);
            Ok(i)
        }
        None if acc.unmapped.is_empty() => Err("this look has no adjustments".into()),
        None => Err(format!("none of this look's settings have a counterpart here ({})", acc.unmapped.join(", "))),
    }
}

/// Read a Luminar looks collection (`.mplumpack`, a zip): every look, grouped by the pack's
/// `GroupName` (else the pack's file name). The entries that couldn't be read while others could
/// are added to `entry_errors`: `(path inside the pack, reason)`.
pub(crate) fn read_mplumpack(path: &str, bytes: &[u8], entry_errors: &mut Vec<(String, String)>) -> Result<Vec<Imported>, String> {
    let mut budget = MAX_ZIP_TOTAL;
    read_mplumpack_within(path, bytes, &mut budget, entry_errors)
}

/// [`read_mplumpack`] unpacking at most `budget` bytes, which it spends: packs inside one zip
/// share the zip's budget.
pub(crate) fn read_mplumpack_within(
    path: &str,
    bytes: &[u8],
    budget: &mut usize,
    entry_errors: &mut Vec<(String, String)>,
) -> Result<Vec<Imported>, String> {
    // spent as each entry unpacks: a pack that fails part way still used its budget
    let mut spent = 0;
    let entries = read_zip_files_spending(bytes, MAX_ZIP_ENTRY, *budget, &mut spent);
    *budget = budget.saturating_sub(spent);
    let ZipFiles { files: entries, failed } = entries?;
    let is_info = |n: &str| n.rsplit('/').next().is_some_and(|b| b.eq_ignore_ascii_case("PresetsInfo.plist"));
    // the pack's group is in `PresetsInfo.plist`: when it can't be unpacked the looks aren't put in another group
    // (an import of a good copy later would add each look again, as a second copy), and the pack fails whole
    if failed.iter().any(|(n, _)| is_info(n)) {
        return Err(failed.iter().map(|(i, e)| format!("{i}: {e}")).collect::<Vec<_>>().join("; "));
    }
    let info = entries
        .iter()
        .find(|(n, _)| is_info(n))
        .and_then(|(_, b)| parse_plist(b).ok())
        .and_then(|p| p.get("GroupName").and_then(Plist::str).map(str::trim).filter(|g| !g.is_empty()).map(str::to_string));
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string());
    let pack = info.or_else(|| stem.as_deref().and_then(group_from_dir)).unwrap_or_else(|| "Luminar Looks".into());
    let mut out = Vec::new();
    // (an entry that can't be unpacked is reported as one that can't be read)
    let mut errors = failed;
    for (inner, data) in &entries {
        if !Path::new(inner).extension().is_some_and(|e| e.eq_ignore_ascii_case("lmp")) {
            continue;
        }
        match read_lmp(inner, data, Some(pack.clone())) {
            Ok(i) => out.push(i),
            Err(e) => errors.push((inner.clone(), e)),
        }
    }
    // no look could be read: the pack fails, with each entry's reason
    if out.is_empty() {
        return Err(if errors.is_empty() {
            "no looks in this collection".into()
        } else {
            errors.iter().map(|(i, e)| format!("{i}: {e}")).collect::<Vec<_>>().join("; ")
        });
    }
    entry_errors.extend(errors);
    Ok(out)
}

#[cfg(test)]
mod tests {
    fn unescape(text: &str) -> String {
        let xml = format!("<string>{text}</string>");
        super::parse_plist(xml.as_bytes()).unwrap().str().unwrap().to_string()
    }
    use super::*;
    use crate::preset_import::read_presets;
    use serde_json::json;

    #[test]
    fn many_ampersands_before_one_semicolon_are_read_once() {
        let hostile = format!("{};&amp;", "&".repeat(200_000));
        assert_eq!(unescape(&hostile), format!("{};&", "&".repeat(200_000)));
        assert_eq!(unescape("&lt;a&gt; &#x10FFFF; &unknownreference;"), "<a> \u{10FFFF} &unknownreference;");
    }

    #[test]
    fn zero_padded_numeric_references_decode() {
        assert_eq!(unescape("C&#0000000097;non &#x0000041; &#000000065;"), "Canon A A");
        assert_eq!(unescape("&abc&#xyz;&;"), "&abc&#xyz;&;");
    }

    #[test]
    fn unescape_rejects_signed_numeric_references() {
        assert_eq!(unescape("&#+65;&#x+41;"), "&#+65;&#x+41;");
        assert_eq!(unescape("&#65;&#x41;"), "AA");
    }

    /// One effect's parameter as Luminar writes it.
    fn param(name: &str, v: f64) -> String {
        format!("<key>{name}</key><dict><key>OptionalDataType</key><integer>0</integer><key>Value</key><real>{v}</real></dict>")
    }

    fn layer(id: &str, amount: f64, blend: &str, effects: &[(&str, String)], sub: &str) -> String {
        let fx: String = effects
            .iter()
            .map(|(e, p)| format!("<dict><key>Identifier</key><string>{e}</string><key>Parameters</key><dict>{p}</dict></dict>"))
            .collect();
        let sub =
            if sub.is_empty() { String::new() } else { format!("<key>Sublayers</key><dict><key>AdjustmentLayers</key><array>{sub}</array></dict>") };
        format!(
            "<dict><key>Amount</key><real>{amount}</real><key>BlendModeIdentifier</key><string>{blend}</string><key>Effects</key><array>{fx}</array>\
             <key>Enabled</key><true/><key>Identifier</key><string>{id}</string>{sub}</dict>"
        )
    }

    fn look(layers: &str, extra: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict><key>AdjustmentLayers</key><array>{layers}</array>{extra}<key>group_identifier</key><string>Custom</string></dict></plist>"
        )
    }

    /// A newer-style look (develop sliders nested in sublayers) written for this test.
    fn modern() -> String {
        let curve = "<key>RGB</key><dict><key>OptionalData</key><array><real>0.5</real><real>0</real><real>0.1</real><real>0.5</real><real>0.5</real><real>1</real><real>0.9</real></array><key>OptionalDataType</key><integer>1</integer><key>Value</key><real>50</real></dict>";
        let sub = [
            layer(
                "DevelopAdjustmentSubLayer",
                1.0,
                "Normal",
                &[(
                    "MIPLDevelopCommonEffectID",
                    param("Exposure", 25.0) + &param("Contrast", 12.0) + &param("Highlights", -30.0) + &param("Temperature", 15.0),
                )],
                &layer("CurveLayer", 1.0, "Normal", &[("MIPLCurveEffect", curve.to_string())], ""),
            ),
            layer("Disabled", 1.0, "Normal", &[("MIPLDevelopCommonEffectID", param("Shadows", 50.0))], "").replace("<true/>", "<false/>"),
        ]
        .concat();
        let layers = [
            layer("DevelopAdjustmentLayer", 1.0, "Normal", &[], &sub),
            layer("AIStructureEffect", 1.0, "Normal", &[("MIPLAIStructureEffect", param("Amount", 20.0) + &param("Boost", 10.0))], ""),
            layer(
                "Half",
                0.5,
                "Normal",
                &[("MIPLVibranceEffect", param("Vibrance", 30.0)), ("MIPLSaturationEffect", param("Saturation", -10.0))],
                "",
            ),
            layer("Hsl", 1.0, "Normal", &[("MIPLChannelsEffect", param("hOrange", -8.0) + &param("sBlue", 12.0) + &param("lGreen", 4.0))], ""),
            layer("Vignette", 1.0, "Normal", &[("MIPLVignetteEffect", param("Amount", -20.0) + &param("Vignette Size", 40.0))], ""),
            layer("Orton", 1.0, "Normal", &[("MIPLOrtonFilterEffect", param("Amount", 15.0))], ""),
            layer("Screened", 1.0, "Screen", &[("MIPLContrastEffect", param("Contrast", 40.0))], ""),
            layer("Untouched", 1.0, "Normal", &[("MIPLSkyEnhancerEffect", String::new())], ""),
        ]
        .concat();
        look(&layers, "<key>uuid</key><string>AB12-CD34</string><key>kMPPresetIdentifierKey</key><string>x 2.lmp</string>")
    }

    #[test]
    fn plists_parse() {
        let p = parse_plist(b"<?xml version=\"1.0\"?><!-- c --><plist><dict><key>a&amp;b</key><string>x &lt;y&#x41;</string><key>n</key><integer>-3</integer><key>e</key><dict/><key>t</key><true/><key>d</key><data>AAEC</data><key>s</key><string/></dict></plist>").unwrap();
        assert_eq!(p.get("a&b").and_then(Plist::str), Some("x <yA"));
        assert_eq!(p.get("n").and_then(Plist::num), Some(-3.0));
        assert_eq!(p.get("e"), Some(&Plist::Dict(vec![])));
        assert_eq!(p.get("t"), Some(&Plist::Bool(true)));
        assert_eq!(p.get("d"), Some(&Plist::Data));
        assert_eq!(p.get("s").and_then(Plist::str), Some(""));
        assert!(parse_plist(b"<plist><dict><key>a</key>").is_err());
        assert!(parse_plist(b"bplist00\x01\x02").is_err());
    }

    #[test]
    fn hostile_nesting_is_an_error_not_a_crash() {
        let deep = format!("<plist>{}{}</plist>", "<array>".repeat(200_000), "</array>".repeat(200_000));
        assert!(parse_plist(deep.as_bytes()).unwrap_err().contains("nested too deeply"));
        let ok = format!("<plist>{}<true/>{}</plist>", "<array>".repeat(20), "</array>".repeat(20));
        assert!(parse_plist(ok.as_bytes()).is_ok());
    }

    #[test]
    fn look_sliders_map_and_the_rest_is_reported() {
        let i = read_presets("/x/Soft Contrast.lmp", modern().as_bytes(), None).unwrap().remove(0);
        let p = &i.preset;
        assert_eq!((p.name.as_str(), p.group.as_str(), p.id.as_str()), ("Soft Contrast", "Imported Presets", "user.lmp.ab12-cd34"));
        let s = &p.settings;
        assert_eq!(s["light"]["exposure"], json!(1.0), "±100 ↔ ±4 EV");
        assert_eq!(s["light"]["contrast"], json!(12.0));
        assert_eq!(s["light"]["highlights"], json!(-30.0));
        assert!(s["light"].get("shadows").is_none(), "disabled layers are ignored");
        assert_eq!(s["effects"]["clarity"], json!(20.0), "Structure → clarity");
        assert_eq!(s["color"]["vibrance"], json!(15.0), "layer opacity scales the slider");
        assert_eq!(s["color"]["saturation"], json!(-5.0));
        assert_eq!(s["mixer"]["orange"]["hue"], json!(-8.0));
        assert_eq!(s["mixer"]["blue"]["sat"], json!(12.0));
        assert_eq!(s["mixer"]["green"]["lum"], json!(4.0));
        assert_eq!(s["vignette"]["amount"], json!(-20.0));
        assert_eq!(s["vignette"]["midpoint"], json!(40.0));
        let temp = s["wb"]["temp"].as_f64().unwrap();
        assert!((temp - 7050.0).abs() < 1.0, "Temperature +15 keeps the 0.8 mired per step shift: {}", s["wb"]);
        let c = s["curve"]["master"].as_array().unwrap();
        assert_eq!(c.len(), 3);
        assert!((c[0]["y"].as_f64().unwrap() - 0.1).abs() < 1e-9 && (c[2]["y"].as_f64().unwrap() - 0.9).abs() < 1e-9);
        assert_eq!(i.unmapped, ["AIStructure.Boost", "OrtonFilter.Amount", "Contrast.Contrast", "Screened: blend mode Screen"]);
        assert!(s["light"]["contrast"] == json!(12.0), "the screen-blended layer isn't folded in");
        lightcraft_develop::DevelopSettings::default().merged(s).expect("valid develop settings");
    }

    #[test]
    fn a_layers_opacity_fades_the_whole_curve() {
        // a curve on a layer at `amount`, as the preset holds it
        let curve = |pts: &[(f64, f64)], amount: f64| {
            let data: String = pts.iter().map(|(x, y)| format!("<real>{x}</real><real>{y}</real>")).collect();
            let rgb = format!("<key>RGB</key><dict><key>OptionalData</key><array><real>0.5</real>{data}</array></dict>");
            let lmp = look(&layer("CurveLayer", amount, "Normal", &[("MIPLCurveEffect", rgb)], ""), "");
            let i = read_presets("Curve.lmp", lmp.as_bytes(), None).unwrap().remove(0);
            let held = i.preset.settings["curve"]["master"].as_array().unwrap().clone();
            let held: Vec<_> = held.iter().map(|p| (p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap())).collect();
            (held.clone(), lightcraft_color::spline::MonotoneCurve::new(&held))
        };
        // the editor keeps points at least 0.01 apart: the stored points must leave room to edit
        let roomy = |pts: &[(f64, f64)], amount: f64| {
            let (held, c) = curve(pts, amount);
            assert!(held.windows(2).all(|w| w[1].0 - w[0].0 >= 0.01 - 1e-9), "{pts:?} at {amount}: points too close: {held:?}");
            c
        };
        // ends close to a corner or to each other: helpers that would crowd another point are left out
        for pts in [&[(0.015, 0.2), (0.8, 0.8)][..], &[(0.2, 0.2), (0.23, 0.23)], &[(0.2, 0.2), (0.215, 0.22), (0.8, 0.8)]] {
            for amount in [0.5, 0.9] {
                roomy(pts, amount);
            }
        }
        // a steep segment next to a moved-in end: the stored curve follows the fade inside it too
        for pts in [&[(0.4, 0.1), (0.41, 0.9)][..], &[(0.2, 0.1), (0.5, 0.2), (0.51, 0.9)]] {
            for amount in [0.5, 0.9] {
                let (full, faded) = (curve(pts, 1.0).1, curve(pts, amount).1);
                for x in (0..=10_000).map(|i| f64::from(i) / 10_000.0) {
                    let (want, got) = (x + (full.eval(x) - x) * amount, faded.eval(x));
                    assert!((want - got).abs() < 0.005, "{pts:?} at {amount}, x = {x}: {got}, not {want}");
                }
            }
        }
        // ends moved in from the corners, on one side or both, and a curve from corner to corner
        for pts in [&[(0.2, 0.2), (0.8, 0.8)][..], &[(0.1, 0.0), (0.5, 0.6), (0.9, 1.0)], &[(0.0, 0.1), (0.7, 0.9)], &[(0.0, 0.1), (1.0, 0.9)]] {
            let (full, half) = (roomy(pts, 1.0), roomy(pts, 0.5));
            for x in (0..=100).map(|i| f64::from(i) / 100.0) {
                let (want, got) = ((x + full.eval(x)) / 2.0, half.eval(x));
                assert!((want - got).abs() < 0.005, "{pts:?} at {x}: {got}, not halfway to the full curve ({want})");
            }
        }
    }

    #[test]
    fn relative_temperature_keeps_the_mired_scale() {
        let lmp =
            look(&layer("Wb", 1.0, "Normal", &[("MIPLWhiteBalanceEffect", param("Temperature", 20.0))], ""), "<key>Name</key><string>Warm</string>");
        let i = read_presets("whatever.lmp", lmp.as_bytes(), None).unwrap().remove(0);
        let temp = i.preset.settings["wb"]["temp"].as_f64().unwrap();
        assert!((temp - 7254.0).abs() < 1.0, "+20 is 0.8 mired per step around 6500 K, not 100 K per step: {temp}");
    }

    #[test]
    fn classic_looks_and_bundles() {
        // the older flat layout: one layer per tool, the look's name inside
        let layers = [
            layer(
                "ToneLayer",
                1.0,
                "Normal",
                &[("MIPLExposureEffect", param("Exposure", 0.0)), ("MIPLHighlightsEffect", param("Shadows", 10.0))],
                "",
            ),
            layer("ClarityLayer", 1.0, "Normal", &[("MIPLClarityEffect", param("Clarity", 20.0))], ""),
            layer("Wb", 1.0, "Normal", &[("MIPLWhiteBalanceEffect", param("Temperature", -15.0) + &param("Tint", 10.0))], ""),
        ]
        .concat();
        let lmp = look(&layers, "<key>Name</key><string>Blue Hour</string>");
        let i = read_presets("whatever.lmp", lmp.as_bytes(), Some("Mine".into())).unwrap().remove(0);
        assert_eq!((i.preset.name.as_str(), i.preset.group.as_str()), ("Blue Hour", "Mine"));
        assert_eq!(i.preset.settings["light"], json!({"shadows": 10.0}));
        assert_eq!(i.preset.settings["effects"]["clarity"], json!(20.0));
        assert_eq!(i.preset.settings["wb"]["tint"], json!(10.0));
        assert!(i.preset.settings["wb"]["temp"].as_f64().unwrap() < 6500.0);
        assert!(i.unmapped.is_empty(), "{:?}", i.unmapped);
        // a bundle's inner file is named after the bundle
        let b = read_presets("/p/Vintage.lmp/Contents/preset.lmp", modern().as_bytes(), None).unwrap();
        assert_eq!(b[0].preset.name, "Vintage");
        // nothing we can carry over: an error that says what was there
        let only = look(&layer("Orton", 1.0, "Normal", &[("MIPLOrtonFilterEffect", param("Amount", 15.0))], ""), "");
        let e = read_presets("Glow.lmp", only.as_bytes(), None).unwrap_err();
        assert!(e.contains("OrtonFilter.Amount"), "{e}");
        assert!(read_presets("x.lmp", b"<plist><dict/></plist>", None).is_err());
    }

    /// A pack's readable looks are imported and its unreadable one is named, whether the pack is chosen on its own or
    /// inside a zip (wanikhawar and CodeRabbit on #6385). Before, a pack that gave any look dropped its errors.
    #[test]
    fn a_packs_unreadable_look_is_named_next_to_its_good_one() {
        use crate::preset_import::read_presets_and_profiles;
        use crate::preset_import::tests::{cut_entry, zip};
        let good = look(&layer("C", 1.0, "Normal", &[("MIPLClarityEffect", param("Clarity", 20.0))], ""), "<key>Name</key><string>Pop 1</string>");
        let pack = cut_entry(zip(&[("Pop 1.lmp", good.as_bytes()), ("Cut.lmp", good.as_bytes())], true), 1);
        let in_zip = zip(&[("Archive/Looks.mplumpack", &pack)], false);
        for (file, bytes, entry) in [("Looks.mplumpack", &pack, "Cut.lmp"), ("download.zip", &in_zip, "Archive/Looks.mplumpack/Cut.lmp")] {
            let read = read_presets_and_profiles(file, bytes, None);
            assert_eq!(read.presets.map(|v| v.len()), Ok(1), "{file}");
            assert!(matches!(read.entry_errors.as_slice(), [(e, why)] if e == entry && !why.is_empty()), "{file}: {:?}", read.entry_errors);
        }
    }

    /// A pack whose `PresetsInfo.plist` (its group) can't be unpacked fails whole, naming the plist, whether chosen on
    /// its own or inside a zip, instead of adding its looks under a group made up from the file name (CodeRabbit on
    /// #6385): a later import of a good copy would add every look a second time.
    #[test]
    fn a_pack_whose_group_cant_be_unpacked_fails() {
        use crate::preset_import::read_presets_and_profiles;
        use crate::preset_import::tests::{cut_entry, zip};
        let good = look(&layer("C", 1.0, "Normal", &[("MIPLClarityEffect", param("Clarity", 20.0))], ""), "<key>Name</key><string>Pop 1</string>");
        let info = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>GroupName</key><string>Magic Light</string></dict></plist>";
        let pack = cut_entry(zip(&[("Pop 1.lmp", good.as_bytes()), ("PresetsInfo.plist", info)], true), 1);
        let alone = read_presets_and_profiles("Looks.mplumpack", &pack, None);
        assert!(alone.presets.as_ref().is_err_and(|e| e.contains("PresetsInfo.plist")), "{:?}", alone.presets.map(|v| v.len()));
        // (a look of its own beside the pack, so the zip gives something and the pack is one failure in it)
        let other =
            look(&layer("S", 1.0, "Normal", &[("MIPLSaturationEffect", param("Saturation", 25.0))], ""), "<key>Name</key><string>Other</string>");
        let in_zip = zip(&[("Archive/Looks.mplumpack", &pack), ("Archive/Other.lmp", other.as_bytes())], false);
        let read = read_presets_and_profiles("download.zip", &in_zip, None);
        let names = read.presets.map(|v| v.into_iter().map(|i| i.preset.name).collect::<Vec<_>>());
        assert_eq!(names, Ok(vec!["Other".to_string()]));
        assert!(
            matches!(read.entry_errors.as_slice(), [(e, why)] if e == "Archive/Looks.mplumpack" && why.contains("PresetsInfo.plist")),
            "{:?}",
            read.entry_errors
        );
    }

    #[test]
    fn packs_group_by_their_name() {
        use crate::preset_import::tests::zip;
        let a = look(&layer("C", 1.0, "Normal", &[("MIPLClarityEffect", param("Clarity", 20.0))], ""), "<key>Name</key><string>Pop 1</string>");
        let b = look(&layer("S", 1.0, "Normal", &[("MIPLSaturationEffect", param("Saturation", 25.0))], ""), "");
        let info = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>GroupName</key><string>Magic Light</string></dict></plist>";
        let pack = zip(
            &[
                ("Pop 1.lmp", a.as_bytes()),
                ("__MACOSX/._Pop 1.lmp", b"junk"),
                ("Pop 2.lmp", b.as_bytes()),
                ("icon@2x.png", b"\x89PNG"),
                ("PresetsInfo.plist", info),
            ],
            true,
        );
        let v = read_presets("/d/Magic Light-2.mplumpack", &pack, None).unwrap();
        let got: Vec<_> = v.iter().map(|i| (i.preset.name.as_str(), i.preset.group.as_str())).collect();
        assert_eq!(got, [("Pop 1", "Magic Light"), ("Pop 2", "Magic Light")]);
        // without PresetsInfo.plist the pack's file name is the group
        let v = read_presets("Seaside Looks.mplumpack", &zip(&[("Pop 2.lmp", b.as_bytes())], false), None).unwrap();
        assert_eq!(v[0].preset.group, "Seaside Looks");
        // a pack inside a downloaded zip, and bundle-style looks in a zip folder
        let outer = zip(&[("Archive/Magic Light-2.mplumpack", &pack), ("Archive/Magic Light.plist", b"<plist/>")], false);
        assert_eq!(read_presets("download.zip", &outer, None).unwrap().len(), 2);
        let bundles = zip(
            &[
                ("Wild Pack/Vintage.lmp/Contents/preset.lmp", modern().as_bytes()),
                ("Wild Pack/Vintage.lmp/Contents/Info.plist", b"<plist><dict/></plist>"),
                ("Wild Pack/Flat.lmp", a.as_bytes()),
            ],
            true,
        );
        let v = read_presets("wild.zip", &bundles, None).unwrap();
        let got: Vec<_> = v.iter().map(|i| (i.preset.name.as_str(), i.preset.group.as_str())).collect();
        assert_eq!(got, [("Vintage", "Wild Pack"), ("Pop 1", "Wild Pack")]);
        assert!(read_presets("empty.mplumpack", &zip(&[("icon.png", b"x")], false), None).is_err());
    }

    #[test]
    fn import_command_reads_looks_and_bundle_folders() {
        let dir = std::env::temp_dir().join(format!("lc-luminar-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Wild/Vintage.lmp/Contents/resources")).unwrap();
        std::fs::write(dir.join("Wild/Vintage.lmp/Contents/preset.lmp"), modern()).unwrap();
        std::fs::write(dir.join("Wild/Vintage.lmp/Contents/Info.plist"), "<plist><dict/></plist>").unwrap();
        std::fs::write(dir.join("Wild/Vintage.lmp/Contents/PkgInfo"), "LMP?????").unwrap();
        let mut s = crate::Session::with_demo();
        let r = s.execute("preset.import", &json!({"paths": [dir.join("Wild").to_string_lossy()]})).unwrap();
        let im = &r["imported"][0];
        assert_eq!((im["name"].as_str(), im["group"].as_str()), (Some("Vintage"), Some("Wild")), "{r}");
        assert!(im["unmapped"].as_array().unwrap().iter().any(|u| u == "OrtonFilter.Amount"));
        // a dropped bundle folder on its own
        let r = s.execute("preset.import", &json!({"paths": [dir.join("Wild/Vintage.lmp").to_string_lossy()], "dryRun": true})).unwrap();
        assert_eq!(r["imported"][0]["group"], json!("Imported Presets"), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_plist_adapter_keeps_luminar_value_mapping() {
        let p = parse_plist(
            b"<dict><key>date</key><date> 2026-01-01T00:00:00Z </date><key>integer</key><integer>-3</integer><key>data</key><data>AAEC</data></dict>",
        )
        .unwrap();
        assert_eq!(p.get("date").and_then(Plist::str), Some(" 2026-01-01T00:00:00Z "));
        assert_eq!(p.get("integer").and_then(Plist::num), Some(-3.0));
        assert_eq!(p.get("data"), Some(&Plist::Data));
    }
    #[test]
    fn shared_plist_refuses_malformed_values_instead_of_repairing_them() {
        for xml in ["<data>not base64!</data>", "<integer>1.5</integer>", "<real>NaN</real>", "<plist><string>x</string>", "<string>x</string>junk"] {
            assert!(parse_plist(xml.as_bytes()).is_err(), "{xml}");
        }
        assert!(parse_plist(b"<string>\xff</string>").is_err());
    }
}
