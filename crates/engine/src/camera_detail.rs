//! The detail a camera recorded in its own raw file (issue #6397): the `camera-raw-defaults` (`crd:`) XMP that Nikon Z
//! bodies write into every NEF, their Picture Control's sharpening and clarity and their noise reduction expressed as
//! Camera Raw slider values. With Settings → Import → "Start raws from the camera's sharpening and noise reduction" a
//! raw's import look starts from them ([`crate::import::ImportDefaults::camera_detail`]).
//!
//! Only detail and local contrast are read, on the scale [`crate::crs`] reads the same `crs:` names. The file's tone and
//! colour fields (`Exposure2012`, `Contrast2012`, `Saturation`, `Highlights2012`, `Shadows2012`) are left out: the
//! camera look fitted to the embedded JPEG already follows them, and adding them would count them twice. Field names
//! and meanings were observed in sample files (CC0 raws from raw.pixls.us); no third-party code was used.

use lightcraft_develop::CameraDetail;

use crate::crs::{Props, parse_num};

/// The detail fields of a packet's `crd:` properties, `None` when it records none of them.
pub fn from_props(props: &Props) -> Option<CameraDetail> {
    let n = |name: &str| props.get(&format!("crd:{name}")).and_then(|v| v.first()).and_then(|s| parse_num(s));
    let d = CameraDetail {
        sharpen_amount: n("Sharpness"),
        sharpen_radius: n("SharpenRadius"),
        sharpen_detail: n("SharpenDetail"),
        sharpen_masking: n("SharpenEdgeMasking"),
        nr_luminance: n("LuminanceSmoothing"),
        nr_detail: n("LuminanceNoiseReductionDetail"),
        nr_contrast: n("LuminanceNoiseReductionContrast"),
        nr_color: n("ColorNoiseReduction"),
        nr_color_detail: n("ColorNoiseReductionDetail"),
        nr_color_smoothness: n("ColorNoiseReductionSmoothness"),
        clarity: n("Clarity2012"),
        texture: n("Texture"),
    };
    (d != CameraDetail::default()).then_some(d)
}

/// [`from_props`] of an XMP packet; `None` when it doesn't parse.
pub fn from_xmp(xmp: &str) -> Option<CameraDetail> {
    from_props(&lightcraft_meta::parse_xmp(xmp).ok()?.properties)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Nikon Z packet as the camera writes it: element values, with a second description holding the defaults.
    const NIKON: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/"><xmp:Rating>0</xmp:Rating></rdf:Description>
<rdf:Description rdf:about="" xmlns:cam="http://ns.adobe.com/camera-raw-defaults/1.0/">
<cam:Exposure2012>0.00</cam:Exposure2012><cam:Contrast2012>-12</cam:Contrast2012><cam:Saturation>4</cam:Saturation>
<cam:LuminanceSmoothing>29</cam:LuminanceSmoothing><cam:ColorNoiseReduction>10</cam:ColorNoiseReduction>
<cam:Sharpness>136</cam:Sharpness><cam:SharpenRadius>2.00</cam:SharpenRadius><cam:SharpenDetail>15</cam:SharpenDetail>
<cam:Clarity2012>4</cam:Clarity2012><cam:Texture>8</cam:Texture><cam:CameraProfile>Camera Vivid</cam:CameraProfile>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;

    #[test]
    fn a_nikon_packet_gives_its_detail_and_leaves_tone_and_colour_out() {
        let d = from_xmp(NIKON).unwrap();
        let mut s = lightcraft_develop::DevelopSettings::for_raw(5000.0, 0.0);
        let before = s.clone();
        d.apply_to(&mut s);
        assert!(s.detail.sharpen_amount > before.detail.sharpen_amount && s.detail.nr_luminance > before.detail.nr_luminance);
        assert!(s.effects.clarity > 0.0 && s.effects.texture > s.effects.clarity);
        assert!(s.detail.nr_color < before.detail.nr_color, "the camera's lighter colour noise reduction");
        // tone and colour: the fitted camera look's, not the packet's
        assert_eq!((s.light, s.color.saturation), (before.light, before.color.saturation));
    }

    #[test]
    fn packets_without_camera_defaults_give_nothing() {
        let crs = NIKON.replace("camera-raw-defaults", "camera-raw-settings");
        assert_eq!(from_xmp(&crs), None, "an edit in crs: is the sidecar's, not the camera's");
        assert_eq!(from_xmp("not xml"), None);
    }
}
