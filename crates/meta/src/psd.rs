//! EXIF, XMP and IPTC image resources in Photoshop PSD and PSB files.

use crate::Embedded;
use craft_metadata::{InventoryError, InventoryXmp, MetadataInventory, XmpKind};
use craft_psd::resources::{Thumbnail, ids};
use craft_psd::{Head, ImageResource, LayerInfoPlacement, PsdFile, Source, TaggedBlock, Version};

/// Photoshop EXIF data 2 resource (secondary EXIF block).
const EXIF_DATA_2: u16 = 1059;
/// Photoshop IPTC-NAA resource.
const IPTC_NAA: u16 = 1028;

/// The EXIF (1058), EXIF data 2 (1059) and XMP (1060) resources of the head `craft-psd` reads
/// (header, colour mode data, image resources). EXIF data 2 is used only as an unambiguous
/// fallback. `None` for a head that does not parse, a second primary EXIF or XMP resource, or XMP
/// that is not UTF-8.
pub(crate) fn parse(bytes: &[u8]) -> Option<Embedded> {
    let head = Head::from_bytes(bytes).ok()?;
    let (exif, xmp) = craft_psd::resources::unique_exif_xmp(&head.resources)?;
    let exif = exif.or_else(|| secondary_exif(&head.resources).ok().flatten());
    Some(Embedded { exif: exif.map(crate::strip_exif_header).map(<[u8]>::to_vec), xmp: xmp.map(str::to_owned), ..Default::default() })
}

fn secondary_exif(resources: &[ImageResource]) -> Result<Option<&[u8]>, InventoryError> {
    let mut blocks = resources.iter().filter(|resource| resource.id == EXIF_DATA_2);
    let exif = blocks.next().map(|resource| resource.data.as_slice());
    if blocks.next().is_some() {
        return Err(InventoryError::Unreadable("malformed PSD/PSB: duplicate EXIF data 2 resource".into()));
    }
    Ok(exif)
}

/// Complete metadata inventory of a PSD/PSB head: a malformed head, resource list, duplicate
/// EXIF/XMP resource, or invalid XMP UTF-8 is refused instead of treated as absent. Both EXIF
/// data resources (1058 and 1059), their TIFF XMP and IPTC tags, the IPTC-NAA resource (1028),
/// and the metadata in every JPEG thumbnail are included in the inventory. Layer structure is
/// checked for smart objects whose payloads lack complete location verification.
pub(crate) fn inventory(bytes: &[u8]) -> Result<MetadataInventory, InventoryError> {
    let head = Head::from_bytes(bytes).map_err(|error| InventoryError::Unreadable(format!("malformed PSD/PSB: {error}")))?;
    let Some((exif, xmp)) = craft_psd::resources::unique_exif_xmp(&head.resources) else {
        return Err(InventoryError::Unreadable("malformed PSD/PSB: duplicate or invalid EXIF/XMP resource".into()));
    };
    let secondary_exif = secondary_exif(&head.resources)?;
    let xmp = xmp.map(str::to_owned);
    if let Some(packet) = xmp.as_deref() {
        craft_metadata::parse_xmp(packet).map_err(|error| InventoryError::Unreadable(format!("malformed PSD/PSB XMP: {error}")))?;
    }
    let iptc: Vec<Vec<u8>> = head.resources.iter().filter(|resource| resource.id == IPTC_NAA).map(|resource| resource.data.clone()).collect();
    let embedded = Embedded { xmp: xmp.clone(), iptc: iptc.first().cloned(), ..Default::default() };
    let xmp = xmp.into_iter().map(|packet| InventoryXmp { packet, kind: XmpKind::Standard }).collect();
    let mut out = MetadataInventory::from_parts(embedded, xmp, Vec::new(), iptc);
    for tiff in exif.into_iter().chain(secondary_exif).map(crate::strip_exif_header) {
        let tagged = crate::exif_inventory(tiff).map_err(|error| InventoryError::Unreadable(format!("malformed PSD/PSB EXIF: {error}")))?;
        out.embedded.exif = out.embedded.exif.or(tagged.embedded.exif);
        out.embedded.xmp = out.embedded.xmp.or(tagged.embedded.xmp);
        out.embedded.iptc = out.embedded.iptc.or(tagged.embedded.iptc);
        out.exif.extend(tagged.exif);
        out.xmp.extend(tagged.xmp);
        out.iptc.extend(tagged.iptc);
    }
    let mut thumbnails = head.resources.iter().filter(|resource| matches!(resource.id, ids::THUMBNAIL_PS4 | ids::THUMBNAIL)).peekable();
    if thumbnails.peek().is_some() {
        // Check standalone metadata and each JPEG separately before combining their XMP packets.
        crate::inventory_has_location(&out).map_err(InventoryError::Unreadable)?;
        for resource in thumbnails {
            let thumbnail = thumbnail_inventory(&resource.data)
                .map_err(|reason| InventoryError::Unreadable(format!("PSD/PSB thumbnail resource {}: {reason}", resource.id)))?;
            out.exif.extend(thumbnail.exif);
            out.xmp.extend(thumbnail.xmp);
            out.iptc.extend(thumbnail.iptc);
        }
        out.xmp.sort_by_key(|entry| matches!(&entry.kind, XmpKind::Extended { .. }));
    }
    verify_layers(bytes, &head)?;
    Ok(out)
}

fn layer_section(bytes: &[u8], version: Version) -> Option<(&[u8], &[u8])> {
    let (len, rest) = if version.is_psb() {
        let (len, rest) = bytes.split_first_chunk::<8>()?;
        (u64::from_be_bytes(*len), rest)
    } else {
        let (len, rest) = bytes.split_first_chunk::<4>()?;
        (u64::from(u32::from_be_bytes(*len)), rest)
    };
    rest.split_at_checked(usize::try_from(len).ok()?)
}

fn is_smart_object_key(key: &[u8; 4]) -> bool {
    craft_psd::smart::is_linked_layer_key(key) || matches!(key, b"SoLd" | b"SoLE" | b"PlLd")
}

fn verify_layers(bytes: &[u8], head: &Head) -> Result<(), InventoryError> {
    let malformed = || InventoryError::Incomplete("malformed PSD/PSB layer and mask section".into());
    let version = head.header.version;
    let start = usize::try_from(head.layer_section_offset).map_err(|_| malformed())?;
    let (section, merged) = layer_section(bytes.get(start..).ok_or_else(malformed)?, version).ok_or_else(malformed)?;
    let merged_pixels = merged.len().checked_sub(2).ok_or_else(malformed)?;
    if section.is_empty() {
        return Ok(());
    }

    // The lazy reader needs an owned source. Copy only through the merged image's compression
    // field and leave encoded channels and global block payloads in that source.
    let prefix = bytes.get(..bytes.len().saturating_sub(merged_pixels)).ok_or_else(malformed)?;
    let mut source = Vec::new();
    source.try_reserve_exact(prefix.len()).map_err(|_| InventoryError::Incomplete("not enough memory to verify PSD/PSB layers".into()))?;
    source.extend_from_slice(prefix);
    let (file, _) = PsdFile::from_source_deferring(Source::new(source), |_, _| true, |_| Ok(false), |_| false)
        .map_err(|error| InventoryError::Incomplete(format!("malformed PSD/PSB layers: {error}")))?;

    // The shared reader selects one layer representation and preserves undecoded tails. A
    // second representation or unrecognized bytes could contain additional layer blocks.
    let (primary, _) = layer_section(section, version).ok_or_else(malformed)?;
    let unverifiable = || InventoryError::Incomplete("PSD/PSB contains unreadable or ambiguous additional layer information".into());
    if let LayerInfoPlacement::GlobalBlock { signature, .. } = &file.layer_info_placement
        && (TaggedBlock::is_foreign_order_signature(signature) || primary.iter().any(|&byte| byte != 0))
    {
        return Err(unverifiable());
    }
    if file.layer_mask_trailing.iter().any(|&byte| byte != 0)
        || file.layer_info.as_ref().and_then(|info| info.padding.as_deref()).is_some_and(|bytes| bytes.iter().any(|&byte| byte != 0))
        || file.layers().iter().any(|layer| layer.extra_trailing.iter().any(|&byte| byte != 0))
    {
        return Err(unverifiable());
    }
    for block in file.global_blocks.iter().chain(file.layers().iter().flat_map(|layer| &layer.blocks)) {
        if is_smart_object_key(&block.key) {
            return Err(InventoryError::Unreadable("PSD/PSB smart-object data cannot be verified for location metadata".into()));
        }
        if block.is_foreign_order() || matches!(&block.key, b"Layr" | b"Lr16" | b"Lr32") {
            return Err(unverifiable());
        }
    }
    Ok(())
}

fn thumbnail_inventory(data: &[u8]) -> Result<MetadataInventory, String> {
    let thumbnail = Thumbnail::from_bytes(data).map_err(|error| error.to_string())?;
    if thumbnail.format != 1 {
        return Err(format!("unverifiable thumbnail format {}", thumbnail.format));
    }
    if thumbnail.width == 0 || thumbnail.height == 0 || thumbnail.bits_per_pixel != 24 || thumbnail.planes != 1 {
        return Err("invalid thumbnail dimensions or sample layout".into());
    }
    // The shared header parser leaves the derived sizes unchecked. The JPEG must fill the
    // entire payload declared here, with resource padding already removed by the PSD reader.
    let compressed_len = data.get(20..24).and_then(|size| size.try_into().ok()).map(u32::from_be_bytes);
    if !compressed_len.is_some_and(|len| usize::try_from(len).ok() == Some(thumbnail.data.len())) {
        return Err("thumbnail compressed size does not match the payload".into());
    }
    if !thumbnail.data.starts_with(b"\xff\xd8") || craft_metadata::cr3::is_cr3(thumbnail.data) {
        return Err("expected JPEG thumbnail data".into());
    }
    let inventory = craft_metadata::inventory(thumbnail.data).map_err(|error| error.reason().to_owned())?;
    crate::inventory_has_location(&inventory)?;
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use crate::Embedded;
    use crate::embedded;
    use crate::{DateTime, Gps, Metadata};

    fn resource(id: u16, name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend_from_slice(&id.to_be_bytes());
        out.push(u8::try_from(name.len()).unwrap());
        out.extend_from_slice(name);
        if !(name.len() + 1).is_multiple_of(2) {
            out.push(0);
        }
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(data);
        if !data.len().is_multiple_of(2) {
            out.push(0);
        }
        out
    }

    fn image_head(version: u16, colour_data: &[u8], resources: &[u8]) -> Vec<u8> {
        let mut out = b"8BPS".to_vec();
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&3u16.to_be_bytes()); // channels
        out.extend_from_slice(&1u32.to_be_bytes()); // height
        out.extend_from_slice(&1u32.to_be_bytes()); // width
        out.extend_from_slice(&8u16.to_be_bytes()); // depth
        out.extend_from_slice(&3u16.to_be_bytes()); // RGB
        out.extend_from_slice(&u32::try_from(colour_data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(colour_data);
        out.extend_from_slice(&u32::try_from(resources.len()).unwrap().to_be_bytes());
        out.extend_from_slice(resources);
        out
    }

    fn image(version: u16, colour_data: &[u8], resources: &[u8]) -> Vec<u8> {
        let mut out = image_head(version, colour_data, resources);
        out.extend_from_slice(if version == 2 { &[0; 8] } else { &[0; 4] }); // empty layer and mask section
        out.extend_from_slice(&[0; 5]); // raw compression and one RGB pixel
        out
    }

    fn dated_metadata() -> Metadata {
        Metadata {
            capture_time: DateTime::parse_exif("2023:05:14 14:40:39"),
            gps: Some(Gps { latitude: 45.0, longitude: 7.0, altitude: None }),
            ..Default::default()
        }
    }

    fn dated_image(version: u16) -> Vec<u8> {
        let exif = crate::write_exif(&dated_metadata());
        image_head(version, &[], &resource(1058, b"", &exif))
    }

    fn jpeg(segments: &[(u8, &[u8])]) -> Vec<u8> {
        let mut jpeg = b"\xff\xd8".to_vec();
        for (marker, payload) in segments {
            jpeg.extend_from_slice(&[0xff, *marker]);
            jpeg.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
            jpeg.extend_from_slice(payload);
        }
        jpeg.extend_from_slice(b"\xff\xd9");
        jpeg
    }

    fn thumbnail(id: u16, segments: &[(u8, &[u8])]) -> Vec<u8> {
        resource(id, b"", &super::Thumbnail::jfif_bytes(1, 1, &jpeg(segments)).unwrap())
    }

    #[test]
    fn psd_capture_time_is_extracted() {
        let expected = dated_metadata().capture_time;
        let actual = crate::extract(&dated_image(1));
        assert_eq!(actual.capture_time, expected);
        assert_eq!(actual.gps, dated_metadata().gps);
    }

    #[test]
    fn psb_capture_time_is_extracted() {
        let expected = dated_metadata().capture_time;
        let actual = crate::extract(&dated_image(2));
        assert_eq!(actual.capture_time, expected);
        assert_eq!(actual.gps, dated_metadata().gps);
    }

    #[test]
    fn psd_extracts_xmp_without_exif() {
        let metadata = Metadata {
            capture_time: DateTime::parse_iso("2024-02-03T04:05:06Z"),
            gps: Some(Gps { latitude: -33.9, longitude: 151.2, altitude: Some(25.0) }),
            title: Some("Embedded XMP".into()),
            ..Default::default()
        };
        let xmp = crate::write_xmp(&metadata, None);
        let file = image(1, &[], &resource(1060, b"", xmp.as_bytes()));
        let actual = crate::extract(&file);
        assert_eq!(actual.capture_time, metadata.capture_time);
        assert_eq!(actual.gps, metadata.gps);
        assert_eq!(actual.title, metadata.title);
    }

    #[test]
    fn psd_normalizes_the_optional_exif_resource_prefix() {
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend(crate::write_exif(&dated_metadata()));
        let file = image(1, &[], &resource(1058, b"", &exif));
        assert_eq!(crate::extract(&file).capture_time, dated_metadata().capture_time);
    }

    #[test]
    fn try_extract_rejects_structurally_malformed_psd_exif() {
        for version in [1, 2] {
            let file = image(version, &[], &resource(1058, b"", b"not a TIFF stream"));
            assert!(matches!(crate::try_extract(&file), Err(crate::ExtractError::MalformedPsd)));
        }
    }

    #[test]
    fn try_extract_accepts_unknown_exif_tags_in_psd() {
        let mut ifd0 = craft_tiff::IfdBuilder::new();
        ifd0.set(0xc001, craft_tiff::Value::Ascii("vendor metadata".into()));
        let exif = craft_tiff::TiffWriter::default().write(&[ifd0]).unwrap();
        let file = image(1, &[], &resource(1058, b"", &exif));
        assert!(crate::try_extract(&file).is_ok());
    }

    #[test]
    fn try_extract_rejects_malformed_psd_xmp_but_extract_remains_best_effort() {
        let file = image(1, &[], &resource(1060, b"", b"<x:xmpmeta><broken"));

        assert_eq!(crate::extract(&file), Metadata::default());
        assert!(matches!(crate::try_extract(&file), Err(crate::ExtractError::MalformedPsd)));
    }

    #[test]
    fn try_extract_rejects_invalid_utf8_psd_xmp() {
        let mut xmp = crate::write_xmp(&dated_metadata(), None).into_bytes();
        let latitude = xmp.windows(2).position(|bytes| bytes == b"45").unwrap();
        xmp[latitude] = 0xff;
        let lossy = crate::parse_xmp(&String::from_utf8_lossy(&xmp)).unwrap();
        assert!(lossy.metadata.gps.is_none(), "lossy decoding hides the corrupted GPS value without an XML error");

        for version in [1, 2] {
            let file = image(version, &[], &resource(1060, b"", &xmp));
            assert!(matches!(crate::try_extract(&file), Err(crate::ExtractError::MalformedPsd)));
            assert_eq!(embedded(&file), Embedded::default());
            assert_eq!(crate::extract(&file), Metadata::default());
        }
    }

    #[test]
    fn psd_xmp_preserves_valid_utf8_and_trailing_nul_trimming() {
        let metadata = Metadata { title: Some("Café 山".into()), ..dated_metadata() };
        let xmp = crate::write_xmp(&metadata, None);
        let mut padded = xmp.as_bytes().to_vec();
        padded.extend_from_slice(b"\0\0");

        for version in [1, 2] {
            let file = image(version, &[], &resource(1060, b"", &padded));
            assert_eq!(embedded(&file).xmp.as_deref(), Some(xmp.as_str()));
            let actual = crate::try_extract(&file).unwrap();
            assert_eq!(actual.gps, metadata.gps);
            assert_eq!(actual.title, metadata.title);
        }
    }

    #[test]
    fn try_extract_rejects_duplicate_psd_exif_and_xmp_resources() {
        let gps = dated_metadata();
        let no_gps = Metadata::default();
        let gps_exif = crate::write_exif(&gps);
        let no_gps_exif = crate::write_exif(&no_gps);
        let gps_xmp = crate::write_xmp(&gps, None);
        let no_gps_xmp = crate::write_xmp(&no_gps, None);

        let duplicate_exif = [resource(1058, b"", &gps_exif), resource(1058, b"", &no_gps_exif)].concat();
        let duplicate_xmp = [resource(1060, b"", gps_xmp.as_bytes()), resource(1060, b"", no_gps_xmp.as_bytes())].concat();

        for (id, resources) in [(1058, duplicate_exif), (1060, duplicate_xmp)] {
            let file = image(1, &[], &resources);
            assert!(matches!(crate::try_extract(&file), Err(crate::ExtractError::MalformedPsd)), "duplicate resource {id} must be rejected");
        }
    }

    #[test]
    fn duplicate_secondary_exif_preserves_primary_exif_and_xmp_for_import() {
        let metadata = dated_metadata();
        let exif = crate::write_exif(&metadata);
        let xmp = crate::write_xmp(&Metadata { title: Some("Document title".into()), ..Default::default() }, None);
        let primary = resource(1058, b"", &exif);
        let secondary = resource(1059, b"", &exif);
        let standalone = resource(1060, b"", xmp.as_bytes());
        for version in [1, 2] {
            let single = image(version, &[], &[standalone.as_slice(), &secondary].concat());
            assert_eq!(crate::try_extract(&single).unwrap().gps, metadata.gps);

            for (primary, gps) in [(primary.as_slice(), metadata.gps), (&[], None)] {
                let resources = [primary, standalone.as_slice(), &secondary, &secondary].concat();
                let file = image(version, &[], &resources);
                let parsed = crate::try_extract(&file).unwrap();
                assert_eq!(parsed.gps, gps);
                assert_eq!(parsed.title.as_deref(), Some("Document title"));
                assert!(crate::complete_inventory(&file).unwrap_err().reason().contains("duplicate EXIF data 2"));
            }
        }
    }

    #[test]
    fn psd_skips_unknown_resources_with_pascal_name_and_payload_padding() {
        let exif = crate::write_exif(&dated_metadata());
        let mut resources = resource(4000, b"xy", &[1, 2, 3]);
        resources.extend(resource(1058, b"", &exif));
        let file = image(1, &[8, 7, 6], &resources);
        assert_eq!(crate::extract(&file).capture_time, dated_metadata().capture_time);
    }

    #[test]
    fn psd_truncation_and_hostile_lengths_return_no_embedded_metadata() {
        let file = dated_image(1);
        for end in 0..file.len() {
            assert_eq!(embedded(&file[..end]), Embedded::default(), "truncated at {end}");
        }

        let mut hostile_colour_length = file.clone();
        hostile_colour_length[26..30].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(embedded(&hostile_colour_length), Embedded::default());

        let mut hostile_resource_length = file.clone();
        hostile_resource_length[30..34].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(embedded(&hostile_resource_length), Embedded::default());

        let mut hostile_payload_length = file;
        hostile_payload_length[42..46].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(embedded(&hostile_payload_length), Embedded::default());
    }

    #[test]
    fn complete_inventory_includes_exif_data_2_and_iptc_place_resources() {
        let exif = crate::write_exif(&dated_metadata());
        let data_2 = image(1, &[], &resource(1059, b"", &exif));
        let inventory = crate::complete_inventory(&data_2).unwrap();
        assert_eq!(inventory.exif.len(), 1);
        assert!(crate::inventory_has_location(&inventory).unwrap());

        let mut iim = vec![0x1c, 2, 90, 0, 4];
        iim.extend_from_slice(b"Rome");
        let iptc = image(1, &[], &resource(1028, b"", &iim));
        let inventory = crate::complete_inventory(&iptc).unwrap();
        assert_eq!(inventory.iptc, vec![iim.clone()]);
        assert!(crate::inventory_has_location(&inventory).unwrap());

        let malformed = image(1, &[], &resource(1028, b"", b"not iptc"));
        let inventory = crate::complete_inventory(&malformed).unwrap();
        assert!(crate::inventory_has_location(&inventory).is_err(), "malformed IPTC-IIM must be refused");
    }

    #[test]
    fn complete_inventory_reads_location_in_secondary_exif_tiff_tags() {
        use craft_tiff::{IfdBuilder, TiffWriter, Value, tags};

        let primary = crate::write_exif(&Metadata { model: Some("Primary".into()), ..Default::default() });
        let standalone = crate::write_xmp(&Metadata { title: Some("Standalone".into()), ..Default::default() }, None);
        let shown =
            r#"<iptc:LocationShown><rdf:Bag><rdf:li rdf:parseType="Resource"><iptc:City>Paris</iptc:City></rdf:li></rdf:Bag></iptc:LocationShown>"#;
        let plain = r#"<dc:format>image/vnd.adobe.photoshop</dc:format>"#;
        for (property, dataset, located) in [(shown, 5, true), (plain, 90, true), (plain, 5, false)] {
            let packet = format!(
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:iptc="http://iptc.org/std/Iptc4xmpExt/2008-02-29/" xmlns:dc="http://purl.org/dc/elements/1.1/">{property}</rdf:Description></rdf:RDF>"#
            );
            let iim = [0x1c, 2, dataset, 0, 4, b'R', b'o', b'm', b'e'];
            let mut ifd = IfdBuilder::new();
            ifd.set(tags::XMP, Value::Byte(packet.as_bytes().to_vec()));
            ifd.set(tags::IPTC_NAA, Value::Undefined(iim.to_vec()));
            let secondary = TiffWriter::default().write(&[ifd]).unwrap();
            let resources = [resource(1058, b"", &primary), resource(1059, b"", &secondary), resource(1060, b"", standalone.as_bytes())];
            let file = image(1, &[], &resources.concat());

            let inventory = crate::complete_inventory(&file).unwrap();
            assert_eq!(inventory.exif, [primary.clone(), secondary]);
            assert_eq!(inventory.embedded.xmp.as_deref(), Some(standalone.as_str()));
            let packets: Vec<_> = inventory.xmp.iter().map(|xmp| xmp.packet.as_str()).collect();
            assert_eq!(packets, [standalone.as_str(), packet.as_str()]);
            assert_eq!(inventory.iptc, [iim.to_vec()]);
            assert_eq!(crate::inventory_has_location(&inventory).unwrap(), located);
        }
    }

    #[test]
    fn complete_inventory_requires_a_complete_tiff_in_exif_resources() {
        let truncated_tiff = b"II*\0\x08\0\0\0";
        let jpeg_markers = b"\xff\xd8\xff\xd9";
        assert!(craft_metadata::inventory(jpeg_markers).is_ok());
        for block in [truncated_tiff.as_slice(), jpeg_markers.as_slice()] {
            let file = image(1, &[], &resource(1059, b"", block));
            assert!(crate::complete_inventory(&file).is_err());
        }
    }

    #[test]
    fn complete_inventory_checks_the_metadata_of_every_thumbnail() {
        use super::ids::{THUMBNAIL, THUMBNAIL_PS4};

        let standalone = crate::write_xmp(&Metadata { title: Some("Document title".into()), ..Default::default() }, None);
        let psd_xmp = resource(1060, b"", standalone.as_bytes());
        let located = dated_metadata();
        let clean = Metadata { gps: None, ..located.clone() };
        for (metadata, title_or_city, expected) in [(located, 90, true), (clean, 5, false)] {
            let exif = [b"Exif\0\0".as_slice(), &crate::write_exif(&metadata)].concat();
            let xmp = crate::write_xmp(&metadata, None);
            let xmp = [b"http://ns.adobe.com/xap/1.0/\0".as_slice(), xmp.as_bytes()].concat();
            let iim = [0x1c, 2, title_or_city, 0, 4, b'R', b'o', b'm', b'e'];
            let iptc = [b"Photoshop 3.0\0".as_slice(), &resource(1028, b"", &iim)].concat();

            for (version, id) in [(1, THUMBNAIL_PS4), (2, THUMBNAIL)] {
                for (marker, payload) in [(0xe1, &exif), (0xe1, &xmp), (0xed, &iptc)] {
                    let resources = [psd_xmp.clone(), thumbnail(id, &[]), thumbnail(id, &[(marker, payload)])].concat();
                    let file = image(version, &[], &resources);
                    let inventory = crate::complete_inventory(&file).unwrap();
                    assert_eq!(inventory.embedded, Embedded { xmp: Some(standalone.clone()), ..Default::default() });
                    assert_eq!(crate::inventory_has_location(&inventory).unwrap(), expected, "resource {id}, marker {marker:#x}");
                }
            }
        }
    }

    #[test]
    fn malformed_or_unverifiable_thumbnails_are_refused() {
        use super::{Thumbnail, ids::THUMBNAIL};

        let clean = Thumbnail::jfif_bytes(1, 1, &jpeg(&[])).unwrap();
        let mut raw = clean.clone();
        raw[..4].copy_from_slice(&0u32.to_be_bytes());
        let mut wrong_size = clean.clone();
        wrong_size[20..24].copy_from_slice(&5u32.to_be_bytes());
        let no_eoi = Thumbnail::jfif_bytes(1, 1, b"\xff\xd8").unwrap();
        let extra_data = Thumbnail::jfif_bytes(1, 1, b"\xff\xd8\xff\xd9extra").unwrap();
        let tiff = Thumbnail::jfif_bytes(1, 1, &crate::write_exif(&dated_metadata())).unwrap();
        for bad in [&clean[..Thumbnail::HEADER_LEN - 1], &raw, &wrong_size, &no_eoi, &extra_data, &tiff] {
            let resources = [thumbnail(THUMBNAIL, &[]), resource(THUMBNAIL, b"", bad)].concat();
            let file = image(1, &[], &resources);
            assert!(crate::complete_inventory(&file).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn extended_xmp_cannot_satisfy_an_announcement_outside_its_thumbnail() {
        use super::ids::{THUMBNAIL, THUMBNAIL_PS4};
        use craft_tiff::{IfdBuilder, TiffWriter, Value, tags};

        let guid = "0123456789ABCDEF0123456789ABCDEF";
        let announcement = format!(
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmpNote="http://ns.adobe.com/xmp/note/" xmpNote:HasExtendedXMP="{guid}"/></rdf:RDF>"#
        );
        let body = crate::write_xmp(&Metadata { title: Some("Linked thumbnail packet".into()), ..Default::default() }, None);
        let standard = [b"http://ns.adobe.com/xap/1.0/\0".as_slice(), announcement.as_bytes()].concat();
        let extra = [
            b"http://ns.adobe.com/xmp/extension/\0".as_slice(),
            guid.as_bytes(),
            &u32::try_from(body.len()).unwrap().to_be_bytes(),
            &[0; 4],
            body.as_bytes(),
        ]
        .concat();
        let linked = thumbnail(THUMBNAIL, &[(0xe1, &standard), (0xe1, &extra)]);
        let clean = crate::complete_inventory(&image(1, &[], &linked)).unwrap();
        assert!(!crate::inventory_has_location(&clean).unwrap());

        let mut ifd = IfdBuilder::new();
        ifd.set(tags::XMP, Value::Byte(announcement.as_bytes().to_vec()));
        let tiff = TiffWriter::default().write(&[ifd]).unwrap();
        let exif = [b"Exif\0\0".as_slice(), &tiff].concat();
        for unresolved in [resource(1060, b"", announcement.as_bytes()), thumbnail(THUMBNAIL_PS4, &[(0xe1, &exif)])] {
            let file = image(1, &[], &[linked.clone(), unresolved].concat());
            assert!(crate::complete_inventory(&file).unwrap_err().reason().contains("announces Extended XMP"));
        }
    }

    fn layered_document(version: craft_psd::Version) -> craft_psd::PsdFile {
        use craft_psd::{LayerSpec, PixelData, PsdBuilder};

        let pixel = PixelData::Rgba8(vec![0, 0, 0, 255]);
        let mut builder = PsdBuilder::new(1, 1).version(version);
        builder.push_layer(LayerSpec::new("Layer", 0, 0, 1, 1, pixel.clone()));
        builder.composite(pixel);
        builder.build().unwrap()
    }

    #[test]
    fn complete_inventory_refuses_smart_object_blocks_in_psd_and_psb() {
        use craft_psd::{LayerInfoPlacement, TaggedBlock, Version, smart::encode_embedded_file};

        let tiff = crate::write_exif(&dated_metadata());
        let exif = [b"Exif\0\0".as_slice(), &tiff].concat();
        let payload = encode_embedded_file("embedded-id", "picture.jpg", &jpeg(&[(0xe1, &exif)]));
        for version in [Version::Psd, Version::Psb] {
            let plain = layered_document(version);
            let original = plain.to_bytes().unwrap();
            let inventory = crate::complete_inventory(&original).unwrap();
            assert!(!crate::inventory_has_location(&inventory).unwrap());

            for key in [*b"lnk2", *b"lnk3", *b"lnkD", *b"lnkE"] {
                let mut global = plain.clone();
                global.global_blocks.push(TaggedBlock::new(key, payload.clone()));
                let mut layer = plain.clone();
                layer.layers_mut()[0].blocks.push(TaggedBlock::new(key, payload.clone()));
                let mut alternate = layer.clone();
                alternate.layer_info_placement = LayerInfoPlacement::GlobalBlock { index: 0, signature: *b"8BIM", key: *b"Layr", padding: None };
                for document in [global, layer, alternate] {
                    let bytes = document.to_bytes().unwrap();
                    assert!(crate::complete_inventory(&bytes).unwrap_err().reason().contains("smart-object data"), "{version:?}, {key:?}");
                    assert!(crate::try_extract(&bytes).is_ok());
                }
            }
            let mut placement = plain;
            placement.layers_mut()[0].blocks.push(TaggedBlock::new(*b"SoLd", b"unreadable".to_vec()));
            assert!(crate::complete_inventory(&placement.to_bytes().unwrap()).unwrap_err().reason().contains("smart-object data"));
        }
    }

    #[test]
    fn complete_inventory_refuses_truncated_or_unread_additional_layer_info() {
        use craft_psd::{TaggedBlock, Version};

        for version in [Version::Psd, Version::Psb] {
            let head = image_head(version.as_u16(), &[], &[]);
            assert!(crate::complete_inventory(&head).is_err());

            let mut document = layered_document(version);
            document.layers_mut()[0].extra_trailing.extend_from_slice(b"8BIMlnk2");
            let malformed = document.to_bytes().unwrap();
            assert!(crate::complete_inventory(&malformed).is_err());

            document.layers_mut()[0].extra_trailing.clear();
            document.global_blocks.push(TaggedBlock::new(*b"Layr", vec![0xff]));
            let alternate = document.to_bytes().unwrap();
            assert!(crate::complete_inventory(&alternate).is_err());
        }
    }

    #[test]
    fn psd_rejects_unknown_versions_and_incomplete_resource_records() {
        let file = dated_image(1);
        let mut unknown_version = file.clone();
        unknown_version[4..6].copy_from_slice(&3u16.to_be_bytes());
        assert_eq!(embedded(&unknown_version), Embedded::default());

        let mut truncated_record = file;
        truncated_record.pop();
        assert_eq!(embedded(&truncated_record), Embedded::default());
    }
}
