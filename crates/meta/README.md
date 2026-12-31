# lightcraft-meta (L1)

Photo metadata: EXIF, XMP (read + write), IPTC-IIM, and the containers that carry them.

## API

| Function | Purpose |
|---|---|
| `read_exif(&[u8]) -> Metadata` | TIFF-structured Exif block (whole TIFF/DNG/raw file, or JPEG APP1 payload with/without `Exif\0\0`). `try_read_exif` reports header errors. |
| `from_tiff(&Tiff) -> Metadata` | Same, from an already parsed stream (used by `lightcraft-raw`). |
| `embedded(&[u8]) -> Embedded` | Sniffs JPEG / PNG / WebP / TIFF / PSD / PSB / Fujifilm RAF / Canon CR3 / HEIF (HEIC, AVIF) and returns the Exif, XMP (+ extended XMP), ICC and IPTC blocks. PSD/PSB EXIF resource 1058 and XMP resource 1060 are read from the bounded image-resource section without decoding pixels. `jpeg_segments`, `png_chunks`, `webp_chunks` are the per-container walkers; HEIF gives the primary image's `Exif` and XMP items, read without decoding (`src/heif.rs`). |
| `parse_xmp(&str) -> Result<XmpData>` | Metadata + the opaque `lc:settings` JSON + every property (`prefix:name`, structs flattened as `a:b/c:d`). |
| `write_xmp(&Metadata, Option<&str>) -> String` | Complete `<?xpacket?>` packet; the second argument is LightCraft's full develop settings JSON. |
| `parse_iptc(&[u8]) -> Metadata` | IIM record 2: title (2:5), keywords (2:25), by-line (2:80), copyright (2:116), caption (2:120), date/time created (2:55/2:60). |
| `extract(&[u8]) -> Metadata` | Everything for a whole file. Precedence: EXIF → IPTC fills gaps → XMP overrides user fields (rating, label, title, caption, artist, copyright, keywords, GPS) and fills the rest. |
| `try_extract(&[u8]) -> Result<Metadata, ExtractError>` | Like `extract`, but reports malformed PSD/PSB headers, image-resource sections, or embedded EXIF/XMP structure (including duplicate EXIF/XMP resources) so callers can fail closed when location absence cannot be established. Other formats remain best-effort. |
| `complete_inventory(&[u8]) -> Result<MetadataInventory, InventoryError>` | Complete metadata inventory for an Original copy with Remove Location enabled: every Exif block and XMP packet (all standard packets and verified Extended XMP), or an explicit refusal from the shared container walkers (PSD/PSB and HEIF/AVIF use their shared complete item/resource readers). |
| `inventory_has_location(&MetadataInventory) -> Result<bool, String>` | Whether any XMP packet or Exif block in a complete inventory names GPS or a place; malformed XMP, truncated property inventories and missing/mismatched Extended XMP are errors, not location-free. |
| `exif_has_location(&[u8]) -> bool` | Whether a TIFF-structured Exif block has GPS tags or unreadable GPS structure anywhere in its IFDs. |
| `embeds_location(&[u8]) -> bool` | Whether a file carries GPS anywhere it can be read from (export's "remove location" check): for HEIF every Exif and XMP item, whichever image it describes, with unreadable items and incomplete item catalogs counted as a location; otherwise what `extract` reads. |
| `recipe_from_exif(&[u8])` | Fujifilm in-camera recipe from a TIFF-structured EXIF block, with or without the `Exif\0\0` prefix. |
| `recipe_from_bytes(&[u8])` | Fujifilm in-camera recipe from a TIFF/DNG file, camera JPEG, or RAF. |
| `read_recipe_file(&Path)` | Bounded header/EXIF read for a recipe, without reading RAF sensor data; returns an error for failed I/O. |

`Metadata` carries camera (make, model, serial, software), lens (make, model, serial, specification), capture
(date-time with UTC offset and milliseconds, exposure time, f-number, ISO incl. extended ISO, focal length and
35 mm equivalent, flash, exposure bias, program, metering, white balance), orientation, GPS, dimensions and the
user fields (artist, copyright, title, caption, keywords, hierarchical keywords, rating −1…5, colour label).

EXIF capture-time candidates are tried in order: DateTimeOriginal, DateTimeDigitized, then IFD0 DateTime. A clock
with more than three colon-separated components is rejected as a whole, allowing the next valid candidate or XMP
fallback to supply the capture time. The original tag remains available in All Metadata. JPEG ICC data is exposed only when its APP2 chunks form a complete, consistent, uniquely numbered sequence;
malformed or truncated ICC sequences leave unrelated readable metadata available and produce no profile.

## XMP namespaces

Written: `dc`, `xmp`, `photoshop`, `exif`, `exifEX`, `tiff`, `lr` (`hierarchicalSubject`) and ours,
`lc` = `http://ns.lightcraft.app/lc/1.0/` (`lc:settings`, an opaque JSON string). Reading canonicalises
prefixes by namespace URI, handles attribute and element forms, `rdf:Seq`/`Bag`/`Alt` (x-default first),
`rdf:parseType="Resource"` and nested-description structs, predefined and numeric entities. Nesting depth
and node count are limited.

An explicitly foreign namespace using a recognized prefix (for example `lc` or `xmp`) cannot supply
recognized properties. Its keys use `Q{hex-encoded namespace URI}local` in `properties` and `values`;
hex encoding keeps `/` reserved for struct paths. Other unknown prefixes keep their existing QName keys.
Merging preserves the original foreign XML rather than writing these opaque keys into the packet.
The parser and merge scanner each cap generated opaque names at 8 MiB per packet, returning `TooComplex`
if repeated use of a long namespace URI would exceed that budget.

## Robustness

No panics on malformed input: proptests feed random bytes to every container walker and random text to the
XMP parser; truncation tests cut a sample JPEG at every byte and exercise truncated PSD/PSB headers and
image-resource records with hostile declared lengths. The same sweep feeds truncated and hostile RAF, JPEG
and TIFF bytes, including declared lengths past the buffer, to the Fujifilm recipe reader.
PSD/PSB XMP resources require valid UTF-8; trailing NUL padding is trimmed after validation.
The HEIF truncation and byte-damage tests cover bounded box and item walks; the reader walks `iloc` once.
Before an unchanged video Original is exported with Remove Location, `verify_video_location_absent`
checks native location metadata and every embedded XMP packet. It rejects GPS properties and
non-empty recognized place names (sublocation, city, state, country and `lc:location`), including
namespace aliases and structured properties. Empty place-name fields — and QuickTime `©xyz`, `loci`
and mdta location atoms a writer left cleared — do not block export. The check reads the same
`moov`/`trak`/`mdia`/`udta` boxes the catalog metadata comes from, and an XMP packet whose flattened
property inventory a size limit cut short is unverifiable, not location-free.

ISO capture-time parsing requires a complete clock and consumes every clock and fractional-second character. Invalid
XMP capture-time values remain available in the raw property map but are not projected into `Metadata`; a later valid
capture-time property can still supply the metadata value. Invalid GPX point times are treated as untimed.

## Sources

CIPA DC-008 (Exif 2.32), TIFF 6.0, Adobe DNG 1.7 (tag numbers), ISO 16684-1 / Adobe XMP Specification
Parts 1–3 (packet, RDF serialisation, standard schemas, JPEG extended XMP), IPTC-IIM 4.2 and the IPTC Photo
Metadata Standard, ITU-T T.81 (JPEG markers), ICC.1 (APP2 embedding), PNG Specification 3rd ed. (`eXIf`,
`iTXt`), the WebP RIFF container specification, Adobe Photoshop File Format Specification (image resource
blocks), ISO/IEC 14496-12 (ISO base media file format: boxes, `meta`, `iinf`, `iloc`, `iref`, `idat`) and
ISO/IEC 23008-12 (HEIF: items, `pitm`, `cdsc` and `dimg` references, the `Exif` item of annex A). XML parsing:
`quick-xml` (MIT). No third-party metadata reader was consulted (heic-rs's metadata test file, MIT / Apache-2.0,
was glanced at only while looking for sample files; its reader was not read). For a HEIF test, the code of avif-serialize
(BSD-3-Clause, the AVIF writer behind our AVIF export) was read only to learn how it lays out the `Exif` item it
writes; files from Apple ImageIO, libheif and ExifTool were examined as files only.
