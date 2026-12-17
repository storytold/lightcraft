//! What an Original export may copy: the file goes out byte for byte, so its own metadata can't be
//! filtered as a rendered file's can. A file holding a field the metadata setting leaves out is refused,
//! and so is one that can't be shown not to (issue #1505).

use super::MetadataPolicy;
use lightcraft_meta::Field;

/// The least a policy has to include for a field to go out.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Needs {
    /// How the picture is stored: every policy.
    Nothing,
    Copyright,
    AllExceptCamera,
    /// Camera and lens data, and every field not listed here.
    All,
}

/// Why `policy` doesn't let `bytes` be copied as they are; `None` when it does.
pub(super) fn refusal(bytes: &[u8], policy: MetadataPolicy) -> Option<String> {
    let allows = match policy {
        MetadataPolicy::All => return None,
        MetadataPolicy::AllExceptCamera => Needs::AllExceptCamera,
        MetadataPolicy::Copyright => Needs::Copyright,
        MetadataPolicy::None => Needs::Nothing,
    };
    let found = lightcraft_meta::inventory(bytes);
    let why = match (found.fields.iter().find(|f| needs(f) > allows), found.unread) {
        (Some(field), _) => format!("it holds {field}, which that setting leaves out"),
        (None, Some(unread)) => format!("its metadata can't be checked: {unread}"),
        (None, None) => return None,
    };
    Some(format!(
        "can't export this original file with the metadata setting `{}`: it is copied unchanged, and {why}; export as JPEG or TIFF instead",
        policy.name()
    ))
}

fn needs(field: &Field) -> Needs {
    match field {
        Field::Exif(tag) => exif(*tag),
        // what a rendered export writes under every policy but `none`; any other name may be a camera's firmware
        Field::Software(name) if name == "LightCraft" => Needs::Copyright,
        Field::Software(_) => Needs::All,
        Field::Gps(_) => Needs::AllExceptCamera,
        Field::Xmp(name) => xmp(name),
        Field::Iptc(record, dataset) => iptc(*record, *dataset),
        Field::Resource(id) => resource(*id),
        Field::Block(_) => Needs::All,
    }
}

/// Tags of TIFF 6.0 and Exif 3.0, and those Windows writes (XPTitle and the like).
fn exif(tag: u16) -> Needs {
    match tag {
        // layout, resolution, orientation and colour of the picture and its thumbnail, the ICC profile
        254..=266 | 273 | 274 | 277..=284 | 292 | 293 | 296 | 297 | 301 | 317..=325 | 332..=347 | 512..=521 | 529..=532 | 34675 => Needs::Nothing,
        // ExifVersion, ComponentsConfiguration, FlashpixVersion, ColorSpace, PixelXDimension, PixelYDimension, Gamma
        36864 | 37121 | 40960..=40963 | 42240 => Needs::Nothing,
        // Artist, Copyright, XPAuthor
        315 | 33432 | 40093 => Needs::Copyright,
        // DocumentName, ImageDescription, UserComment, XPTitle, XPComment, XPKeywords, XPSubject, Rating, RatingPercent
        269 | 270 | 37510 | 40091 | 40092 | 40094 | 40095 | 18246 | 18249 => Needs::AllExceptCamera,
        // DateTime, DateTimeOriginal, DateTimeDigitized, their offsets and fractions
        306 | 36867 | 36868 | 36880..=36882 | 37520..=37522 => Needs::AllExceptCamera,
        _ => Needs::All,
    }
}

fn xmp(path: &str) -> Needs {
    if let Some((name, fields)) = path.split_once('/') {
        // a field of a structure goes out when the structure is one of these and has such a field
        let known = match name {
            "Iptc4xmpExt:LocationShown" | "Iptc4xmpExt:LocationCreated" => place_field(fields),
            "mwg-rs:Regions" => fields.split('/').all(region_field),
            _ => false,
        };
        return if known { Needs::AllExceptCamera } else { Needs::All };
    }
    match path {
        "tiff:ImageWidth" | "tiff:ImageLength" | "tiff:Orientation" | "tiff:XResolution" | "tiff:YResolution" | "tiff:ResolutionUnit" => {
            Needs::Nothing
        }
        "exif:PixelXDimension" | "exif:PixelYDimension" | "exif:ColorSpace" | "exif:ExifVersion" | "dc:format" => Needs::Nothing,
        "photoshop:ColorMode" | "photoshop:ICCProfile" => Needs::Nothing,
        "dc:creator" | "dc:rights" | "tiff:Artist" | "tiff:Copyright" => Needs::Copyright,
        "xmpRights:Marked" | "xmpRights:Owner" | "xmpRights:UsageTerms" | "xmpRights:WebStatement" => Needs::Copyright,
        "dc:title" | "dc:description" | "dc:subject" | "lr:hierarchicalSubject" | "tiff:ImageDescription" | "exif:UserComment" => {
            Needs::AllExceptCamera
        }
        "photoshop:Headline" | "Iptc4xmpCore:AltTextAccessibility" | "Iptc4xmpCore:ExtDescrAccessibility" | "mwg-rs:Regions" => {
            Needs::AllExceptCamera
        }
        "xmp:Rating" | "xmp:Label" | "xmp:CreateDate" | "xmp:ModifyDate" | "xmp:MetadataDate" => Needs::AllExceptCamera,
        "photoshop:DateCreated" | "exif:DateTimeOriginal" | "exif:DateTimeDigitized" | "tiff:DateTime" => Needs::AllExceptCamera,
        "photoshop:City" | "photoshop:State" | "photoshop:Country" => Needs::AllExceptCamera,
        "Iptc4xmpCore:Location" | "Iptc4xmpCore:CountryCode" => Needs::AllExceptCamera,
        "Iptc4xmpExt:LocationShown" | "Iptc4xmpExt:LocationCreated" => Needs::AllExceptCamera,
        _ if path.starts_with("exif:GPS") => Needs::AllExceptCamera,
        _ => Needs::All,
    }
}

/// The fields of an IPTC Extension location.
fn place_field(name: &str) -> bool {
    match name.strip_prefix("Iptc4xmpExt:") {
        Some(name) => {
            matches!(name, "City" | "CountryCode" | "CountryName" | "LocationId" | "LocationName" | "ProvinceState" | "Sublocation" | "WorldRegion")
        }
        None => matches!(name, "exif:GPSLatitude" | "exif:GPSLongitude" | "exif:GPSAltitude" | "exif:GPSAltitudeRef"),
    }
}

/// The names in the structure of face and focus regions.
fn region_field(name: &str) -> bool {
    match name.strip_prefix("mwg-rs:") {
        Some(name) => matches!(name, "AppliedToDimensions" | "RegionList" | "Area" | "Name" | "Type" | "Description" | "FocusUsage" | "BarCodeValue"),
        None => matches!(name, "stDim:w" | "stDim:h" | "stDim:unit" | "stArea:x" | "stArea:y" | "stArea:w" | "stArea:h" | "stArea:d" | "stArea:unit"),
    }
}

fn iptc(record: u8, dataset: u8) -> Needs {
    match (record, dataset) {
        // the model version and the character set
        (1, 0 | 90) | (2, 0) => Needs::Nothing,
        // by-line, copyright notice
        (2, 80 | 116) => Needs::Copyright,
        // object name, keywords, creation and digitization date and time, headline, caption
        (2, 5 | 25 | 55 | 60 | 62 | 63 | 105 | 120) => Needs::AllExceptCamera,
        _ if Field::Iptc(record, dataset).is_iptc_place() => Needs::AllExceptCamera,
        _ => Needs::All,
    }
}

/// Image resource ids of the Photoshop file format. A document's layers, channels, guides, thumbnail and print setup
/// are its picture; ids not listed (channel names, a URL list, a plug-in's own data, an unknown one) may hold anything.
fn resource(id: u16) -> Needs {
    match id {
        1005 | 1007 | 1010..=1016 | 1024 | 1026 | 1032 | 1033 | 1036 | 1037 | 1039 | 1041 | 1043 | 1044 | 1049 | 1053 => Needs::Nothing,
        1061 | 1062 | 1064 | 1069 | 1072 | 1077 | 1078 | 2000..=2997 => Needs::Nothing,
        // copyright flag, copyright URL
        1034 | 1035 => Needs::Copyright,
        _ => Needs::All,
    }
}
