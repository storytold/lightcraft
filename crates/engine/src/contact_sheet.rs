//! Paginated contact sheets, rendered with the normal export pipeline and packaged as PDF
//! ([`crate::pdf`]).
use crate::export::{Anchor, ExportFormat, ExportOptions, Watermark, draw_watermark, encode_image};
use crate::{Session, media::RenderJob};
use lightcraft_pipeline::{OutputDepth, OutputSpace};
use lightcraft_raster::Rgba8;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Options {
    pub paper: String,
    pub landscape: bool,
    pub columns: usize,
    pub rows: usize,
    pub captions: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { paper: "a4".into(), landscape: false, columns: 3, rows: 4, captions: true }
    }
}

impl Options {
    pub fn parse(p: &Value) -> Result<Self, String> {
        let mut settings = p.as_object().cloned().ok_or("params must be an object")?;
        settings.remove("path");
        settings.remove("ids");
        settings.remove("id");
        let o: Self = serde_json::from_value(Value::Object(settings)).map_err(|e| e.to_string())?;
        o.layout()?;
        Ok(o)
    }

    fn layout(&self) -> Result<Layout, String> {
        if !(1..=8).contains(&self.columns) || !(1..=10).contains(&self.rows) {
            return Err("columns must be 1–8 and rows 1–10".into());
        }
        let (mut w, mut h) = match self.paper.as_str() {
            "a4" => (595.28, 841.89),
            "letter" => (612.0, 792.0),
            _ => return Err("paper must be a4 or letter".into()),
        };
        if self.landscape {
            std::mem::swap(&mut w, &mut h);
        }
        // Fixed 150 dpi, bounded paper sizes and grid dimensions keep allocations predictable.
        let width = (w * 150.0 / 72.0_f64).round() as usize;
        let height = (h * 150.0 / 72.0_f64).round() as usize;
        Ok(Layout { points: (w, h), width, height, cell_w: (width - 120) / self.columns, cell_h: (height - 120) / self.rows })
    }
}

struct Layout {
    points: (f64, f64),
    width: usize,
    height: usize,
    cell_w: usize,
    cell_h: usize,
}

pub struct Prepared {
    options: Options,
    items: Vec<(String, RenderJob)>,
    /// Photos left off the sheet (a video has no frame yet): file name and reason.
    skipped: Vec<(String, String)>,
    pub history: Vec<crate::export::HistoryExport>,
}

pub struct Document {
    pub bytes: Vec<u8>,
    pub pages: usize,
    pub photos: usize,
}

/// Sets up the PDF for `photos`: videos are left off the sheet with a warning (their cells
/// reflow), and the returned [`Prepared`] holds one render job per remaining photo.
pub fn prepare(session: &mut Session, p: &Value) -> Result<Prepared, String> {
    let options = Options::parse(p)?;
    if let Some(ids) = p.get("ids") {
        let a = ids.as_array().ok_or("ids must be an array of photo ids")?;
        if a.iter().any(|v| v.as_u64().is_none()) {
            return Err("ids must contain only photo ids".into());
        }
    }
    if p.get("id").is_some_and(|v| v.as_u64().is_none()) {
        return Err("id must be a photo id".into());
    }
    let ids = session.targets_in_shown_order(p).map_err(|e| e.to_string())?;
    if ids.is_empty() || ids.len() > 1000 {
        return Err("select between 1 and 1000 photos".into());
    }
    let l = options.layout()?;
    // A video has no frame yet: leave it off the sheet (the grid reflows around it) and report
    // it, rather than failing the whole sheet with "no such photo".
    let mut skipped = Vec::new();
    let mut printable = Vec::with_capacity(ids.len());
    for id in ids {
        let photo = session.catalog.photo(id).ok_or("no such photo")?;
        if photo.is_video() {
            skipped.push((photo.file_name.clone(), "a video: not on a contact sheet (no frame yet)".to_string()));
        } else {
            printable.push(id);
        }
    }
    if printable.is_empty() {
        return Err("none of the selected photos can be on a contact sheet: they are videos".into());
    }
    if printable.len().div_ceil(options.columns * options.rows) > 100 {
        return Err("contact sheets are limited to 100 pages; increase the grid size or select fewer photos".into());
    }
    let (items, history) = session.prepare_settled(&printable, |session| {
        let mut items = Vec::with_capacity(printable.len());
        let history = printable.iter().filter_map(|&id| session.prepare_history_export(id)).collect();
        for &id in &printable {
            let name = session.catalog.photo(id).ok_or("no such photo")?.file_name.clone();
            let job = session.export_job(id, l.cell_w - 16, l.cell_h - 48, OutputSpace::Srgb, OutputDepth::U8)?;
            items.push((name, job));
        }
        Ok((items, history))
    })?;
    Ok(Prepared { options, items, skipped, history })
}

impl Prepared {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no photo remains for the sheet (all were videos).
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Photos the sheet leaves out, with the reason for each ([`Self::len`] counts the rest).
    pub fn skipped(&self) -> &[(String, String)] {
        &self.skipped
    }

    /// Cancellation produces no partial document; callers write only after this succeeds.
    pub fn run(self, progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<Document, String> {
        let l = self.options.layout()?;
        let capacity = self.options.columns * self.options.rows;
        let photos = self.items.len();
        let pages = photos.div_ceil(capacity);
        let mut pdf = crate::pdf::Pdf::new(Vec::new())?;
        let mut page = Rgba8::filled(l.width, l.height, [255; 4]);
        for (i, (name, job)) in self.items.into_iter().enumerate() {
            if !progress(i, &name) {
                return Err("Contact sheet cancelled".into());
            }
            let image = job.run().rendered?.image;
            let slot = i % capacity;
            let x = 60 + slot % self.options.columns * l.cell_w;
            let y = 60 + slot / self.options.columns * l.cell_h;
            // The renderer fits within the requested rectangle and applies crop/orientation.
            if image.width > l.cell_w - 16 || image.height > l.cell_h - 48 {
                return Err("render exceeded contact sheet cell".into());
            }
            blit(&mut page, &image, x + (l.cell_w - image.width) / 2, y + (l.cell_h - 40 - image.height) / 2)?;
            if self.options.captions {
                let mut caption = Rgba8::filled(l.cell_w - 16, 28, [255; 4]);
                draw_watermark(
                    &mut caption,
                    &Watermark {
                        text: caption_text(&name, l.cell_w - 16),
                        size: 0.5,
                        opacity: 1.0,
                        anchor: Anchor::Center,
                        inset_x: 0.0,
                        inset_y: 0.0,
                        color: [32; 3],
                        shadow: false,
                        ..Default::default()
                    },
                );
                blit(&mut page, &caption, x + 8, y + l.cell_h - 36)?;
            }
            if slot + 1 == capacity || i + 1 == photos {
                let jpg = encode_image(&page, &ExportOptions { format: ExportFormat::Jpeg, quality: 92, ..Default::default() })?;
                if pdf.len().saturating_add(jpg.len()) > 256 * 1024 * 1024 {
                    return Err("contact sheet exceeds 256 MiB; select fewer photos".into());
                }
                pdf.image_page(&jpg, l.width, l.height, l.points, "")?;
                page.data.fill([255; 4]);
            }
        }
        if !progress(photos, "PDF") {
            return Err("Contact sheet cancelled".into());
        }
        Ok(Document { bytes: pdf.finish("")?, pages, photos })
    }
}

fn caption_text(name: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let clean: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let cells: Vec<_> = clean.graphemes(true).collect();
    // A conservative one-em budget at 14 px also accommodates the optional CJK faces.
    let limit = (width / 14).max(3);
    if cells.len() <= limit {
        return clean;
    }
    let left = limit / 2;
    let right = limit - left - 1;
    format!("{}…{}", cells.iter().take(left).copied().collect::<String>(), cells.iter().skip(cells.len() - right).copied().collect::<String>())
}

fn blit(dst: &mut Rgba8, src: &Rgba8, x: usize, y: usize) -> Result<(), String> {
    if x.checked_add(src.width).is_none_or(|w| w > dst.width) || y.checked_add(src.height).is_none_or(|h| h > dst.height) {
        return Err("contact sheet image outside page".into());
    }
    for row in 0..src.height {
        let start = (y + row) * dst.width + x;
        let a = dst.data.get_mut(start..start + src.width).ok_or("invalid page buffer")?;
        let b = src.data.get(row * src.width..(row + 1) * src.width).ok_or("invalid render buffer")?;
        for (dst, src) in a.iter_mut().zip(b) {
            let alpha = u32::from(src[3]);
            for channel in 0..3 {
                dst[channel] = ((u32::from(src[channel]) * alpha + u32::from(dst[channel]) * (255 - alpha) + 127) / 255) as u8;
            }
            dst[3] = 255;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Out-of-range settings, bad ids and too many pages are refused.
    #[test]
    fn validates_settings_and_selection() {
        let mut s = Session::with_demo();
        for p in [
            json!({"columns": 0}),
            json!({"rows": 11}),
            json!({"paper": "poster"}),
            json!({"landscape": "yes"}),
            json!({"typo": 2}),
            json!({"ids": ["bad"]}),
            json!({"ids": []}),
        ] {
            assert!(prepare(&mut s, &p).is_err(), "{p}");
        }
        let a = Options::default().layout().unwrap();
        let b = Options { landscape: true, ..Default::default() }.layout().unwrap();
        assert_eq!((a.width, a.height), (b.height, b.width));
        let id = s.catalog.photos().next().unwrap().id.0;
        assert!(prepare(&mut s, &json!({"ids": [id, u64::MAX]})).is_err());
        assert!(prepare(&mut s, &json!({"ids": vec![id; 1001]})).is_err());
        assert!(prepare(&mut s, &json!({"ids": vec![id; 101], "columns": 1, "rows": 1})).is_err());
    }

    /// A video is left off the sheet with a warning; only clips is a clear error.
    #[test]
    fn a_video_is_left_off_the_sheet_with_a_warning() {
        use lightcraft_catalog::{MediaKind, Op, Photo, Source};
        let mut s = Session::with_demo();
        let still = s.catalog.photos().next().expect("a demo photo").id.0;
        let video = s.catalog.alloc_photo_id();
        let mut p =
            Photo::new(video, Source::File { path: "/lightcraft-sheet-video/clip.mp4".into() }, "clip.mp4", "MP4", 1920, 1080, "2026-05-04T10:00:00");
        p.kind = MediaKind::Video;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let prepared = prepare(&mut s, &json!({"ids": [still, video.0]})).unwrap();
        assert_eq!(prepared.len(), 1, "the still is on the sheet");
        assert_eq!(prepared.skipped()[0].0, "clip.mp4");
        assert!(prepared.skipped()[0].1.contains("not on a contact sheet"));
        // only clips: a clear error, not an empty sheet
        let err = prepare(&mut s, &json!({"ids": [video.0]})).err().expect("only a video");
        assert!(err.contains("videos"), "{err}");
    }

    #[test]
    fn transparent_pixels_composite_over_white() {
        let mut dst = Rgba8::filled(3, 1, [255; 4]);
        let src = Rgba8 { width: 3, height: 1, data: vec![[0, 0, 0, 0], [255, 0, 0, 128], [10, 20, 30, 255]] };
        blit(&mut dst, &src, 0, 0).unwrap();
        assert_eq!(dst.data, vec![[255; 4], [255, 127, 127, 255], [10, 20, 30, 255]]);
        assert!(blit(&mut dst, &src, usize::MAX, 0).is_err());
    }

    #[test]
    fn unicode_captions_are_rasterized() {
        assert_eq!(caption_text("very-long-éééé-filename.jpg", 140), "very-….jpg");
        assert_eq!(caption_text("café\n.jpg", 300), "café .jpg");
        let mut img = Rgba8::filled(360, 28, [255; 4]);
        draw_watermark(
            &mut img,
            &Watermark {
                text: "Été – Straße café.jpg".into(),
                size: 0.5,
                opacity: 1.0,
                anchor: Anchor::Center,
                inset_x: 0.0,
                inset_y: 0.0,
                color: [32; 3],
                shadow: false,
                ..Default::default()
            },
        );
        assert!(img.data.iter().filter(|p| p[0] < 128).count() > 100);
        let mut ascii = Rgba8::filled(360, 28, [255; 4]);
        draw_watermark(
            &mut ascii,
            &Watermark {
                text: "Ete - Strasse cafe.jpg".into(),
                size: 0.5,
                opacity: 1.0,
                anchor: Anchor::Center,
                inset_x: 0.0,
                inset_y: 0.0,
                color: [32; 3],
                shadow: false,
                ..Default::default()
            },
        );
        assert_ne!(img, ascii);
    }

    #[test]
    fn pagination_xref_and_cancellation() {
        let mut s = Session::with_demo();
        let ids: Vec<_> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
        let p = json!({"ids": ids, "columns": 1, "rows": 2, "captions": false});
        let mut seen = Vec::new();
        let doc = prepare(&mut s, &p)
            .unwrap()
            .run(&mut |i, _| {
                seen.push(i);
                true
            })
            .unwrap();
        assert_eq!((doc.pages, doc.photos), (2, 3));
        assert_eq!(seen, vec![0, 1, 2, 3]);
        let text = String::from_utf8_lossy(&doc.bytes);
        assert!(text.contains("/Count 2 /Kids [3 0 R 6 0 R]"));
        let xref = text.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse::<usize>().unwrap();
        assert!(doc.bytes[xref..].starts_with(b"xref\n0 9\n"));
        let xref_text = std::str::from_utf8(&doc.bytes[xref..]).unwrap();
        for (index, line) in xref_text.lines().skip(3).take(8).enumerate() {
            let offset = line.split_whitespace().next().unwrap().parse::<usize>().unwrap();
            assert!(doc.bytes[offset..].starts_with(format!("{} 0 obj\n", index + 1).as_bytes()));
        }
        assert!(prepare(&mut s, &p).unwrap().run(&mut |_, _| false).is_err());
    }

    fn first_page(bytes: &[u8]) -> Rgba8 {
        let start = bytes.windows(2).position(|v| v == [0xff, 0xd8]).unwrap();
        let end = bytes[start..].windows(2).position(|v| v == [0xff, 0xd9]).unwrap() + start + 2;
        lightcraft_codecs::decode(&bytes[start..end], Default::default()).unwrap().to_srgb8()
    }

    #[test]
    fn sheet_uses_current_edits_and_captions() {
        let mut s = Session::with_demo();
        let p = json!({"columns": 1, "rows": 2, "captions": false});
        let plain = first_page(&prepare(&mut s, &p).unwrap().run(&mut |_, _| true).unwrap().bytes);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
        let bright = first_page(&prepare(&mut s, &p).unwrap().run(&mut |_, _| true).unwrap().bytes);
        let sum = |img: &Rgba8| img.data.iter().map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2])).sum::<u64>();
        assert!(sum(&bright) > sum(&plain), "sheet ignored develop settings");
        let captions = first_page(&prepare(&mut s, &json!({"columns": 1, "rows": 2})).unwrap().run(&mut |_, _| true).unwrap().bytes);
        assert!(sum(&captions) < sum(&bright), "captions absent from PDF pixels");
        assert_eq!((plain.width, plain.height), (1240, 1754));
    }
}
