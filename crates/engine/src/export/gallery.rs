//! Portable, script-free photo galleries. Paths consist only of our own sequence numbers
//! and known extensions. Photo metadata is text, never a path, link or HTML fragment.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use lightcraft_catalog::{AlbumId, PhotoId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ExportFormat, ExportOptions, PreparedExport, prepare_batch};
use crate::Session;

mod pages;

pub const DEFAULT_PRESET: &str = "Web / Portfolio";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    path: String,
    ids: Option<Vec<PhotoId>>,
    album: Option<AlbumId>,
    preset: Option<String>,
    watermark: Option<Value>,
    title: Option<String>,
    description: Option<String>,
    #[serde(default)]
    titles: bool,
    #[serde(default)]
    captions: bool,
    #[serde(default)]
    keywords: bool,
    #[serde(default)]
    download: bool,
    #[serde(default)]
    labels: Labels,
}

/// Capture the submitting window's language before a worker renders the pages.
/// A standalone command can supply the same labels without depending on the UI.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Labels {
    language: String,
    photos: String,
    photo: String,
    previous: String,
    next: String,
    download: String,
    keywords: String,
}

impl Labels {
    pub fn translated(language: &str, tr: impl Fn(&'static str) -> &'static str) -> Self {
        Self {
            language: language.to_owned(),
            photos: tr("Photos").to_owned(),
            photo: tr("Photo").to_owned(),
            previous: tr("Previous Photo").to_owned(),
            next: tr("Next Photo").to_owned(),
            download: tr("Download").to_owned(),
            keywords: tr("Keywords").to_owned(),
        }
    }

    fn check(&self) -> Result<(), String> {
        let mut parts = self.language.split('-');
        let primary = parts.next().unwrap_or_default();
        if self.language.len() > 63
            || !(2..=8).contains(&primary.len())
            || !primary.bytes().all(|b| b.is_ascii_alphabetic())
            || !parts.all(|part| (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err("give a gallery language tag such as en or pt-BR".into());
        }
        for label in [&self.photos, &self.photo, &self.previous, &self.next, &self.download, &self.keywords] {
            if label.trim().is_empty() || label.len() > 1024 {
                return Err("gallery labels must be nonempty and at most 1024 bytes each".into());
            }
        }
        Ok(())
    }
}

impl Default for Labels {
    fn default() -> Self {
        Self::translated("en", |s| s)
    }
}

struct PhotoText {
    title: String,
    caption: String,
    keywords: String,
}

pub(super) struct Picture {
    pub image: Vec<u8>,
    pub thumb: Vec<u8>,
    pub warnings: Vec<String>,
}

/// The selected photos and their edits are fixed at submission, before starting the worker.
pub struct Prepared {
    folder: PathBuf,
    labels: Labels,
    title: String,
    description: String,
    download: bool,
    extension: &'static str,
    items: Vec<(PreparedExport, PhotoText)>,
}

fn destination(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    let name = path.file_name().filter(|n| !n.to_string_lossy().trim().is_empty()).ok_or("choose a new gallery folder")?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let folder = fs::canonicalize(parent).map_err(|e| format!("{}: {e}", parent.display()))?.join(name);
    if folder.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("{} already exists. Choose a new gallery folder.", folder.display()));
    }
    Ok(folder)
}

fn photos(s: &Session, request: &Request) -> Result<Vec<PhotoId>, String> {
    let ids = match (&request.ids, request.album) {
        (Some(_), Some(_)) => return Err("give either ids or an album".into()),
        (Some(ids), None) => ids.clone(),
        (None, Some(id)) => {
            let album = s.catalog.album(id).ok_or("no such album")?;
            if album.folder {
                return Err("choose an album, not an album folder".into());
            }
            s.catalog.album_photos(id).into_iter().filter(|&id| s.catalog.photo(id).is_some_and(|p| !p.deleted)).collect()
        }
        (None, None) => s.selected(),
    };
    // As with contact sheets, bound the number of prepared render jobs held at once.
    if ids.is_empty() || ids.len() > 1000 {
        return Err("a gallery needs between 1 and 1000 photos".into());
    }
    Ok(ids)
}

fn settings(s: &Session, request: &Request) -> Result<ExportOptions, String> {
    let mut params = json!({"preset": request.preset.as_deref().unwrap_or(DEFAULT_PRESET)});
    if let Some(watermark) = &request.watermark {
        params["watermark"] = watermark.clone();
    }
    let opts = ExportOptions::from_params(&s.export_params(&params)?).map_err(|e| e.to_string())?;
    if !matches!(opts.format, ExportFormat::Jpeg | ExportFormat::Png | ExportFormat::Webp | ExportFormat::Avif) || opts.hdr {
        return Err("choose a JPEG, PNG, WebP or AVIF preset with HDR output turned off".into());
    }
    if opts.add_to_photos {
        return Err("choose a preset without Add to Photos for the gallery".into());
    }
    Ok(opts)
}

/// Validate the entire request before reserving the output folder or writing any files.
pub fn prepare(s: &mut Session, params: &Value) -> Result<Prepared, String> {
    if cfg!(target_arch = "wasm32") {
        return Err("web gallery export needs the desktop app or lightcraft-cli".into());
    }
    let request = Request::deserialize(params).map_err(|e| e.to_string())?;
    request.labels.check()?;
    let folder = destination(&request.path)?;
    s.check_write_target(&request.path)?;
    let opts = settings(s, &request)?;
    let ids = photos(s, &request)?;
    let title = request.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&request.labels.photos).to_owned();
    let description = request.description.unwrap_or_default();
    if title.len() > 4096 || description.len() > 65536 {
        return Err("the gallery title or description is too long".into());
    }
    let mut texts = Vec::with_capacity(ids.len());
    let mut text_bytes = 0usize;
    for (i, &id) in ids.iter().enumerate() {
        let photo = s.catalog.photo(id).filter(|p| !p.deleted).ok_or_else(|| format!("no such photo: {}", id.0))?;
        let m = &photo.meta;
        let title = if request.titles && !m.title.trim().is_empty() { m.title.clone() } else { format!("{} {}", request.labels.photo, i + 1) };
        let caption = if request.captions { m.caption.clone() } else { String::new() };
        let keywords = if request.keywords { s.catalog.export_keywords(&m.keywords).flat.join(", ") } else { String::new() };
        text_bytes = text_bytes.saturating_add(title.len()).saturating_add(caption.len()).saturating_add(keywords.len());
        if text_bytes > 4 * 1024 * 1024 {
            return Err("the gallery's photo text exceeds 4 MiB. Include fewer fields or photos.".into());
        }
        texts.push(PhotoText { title, caption, keywords });
    }
    let items = prepare_batch(s, &ids, &opts)?.into_iter().zip(texts).collect();
    Ok(Prepared { folder, labels: request.labels, title, description, download: request.download, extension: opts.format.extension(), items })
}

fn write(folder: &Path, name: &str, data: &[u8]) -> Result<(), String> {
    if fs::canonicalize(folder).as_deref().ok() != Some(folder) {
        return Err("the destination folder changed during gallery export".into());
    }
    let path = folder.join(name);
    lightcraft_catalog::safe_file::write_new(&path, data).map_err(|e| format!("{}: {e}", path.display()))
}

impl Prepared {
    pub fn count(&self) -> usize {
        self.items.len()
    }

    /// Reserve a fresh directory, then write the entry page last. Never replace an existing
    /// gallery or remove a folder someone else could have put files in.
    pub fn run(self, mut progress: impl FnMut(usize, &str) -> bool) -> Result<Value, String> {
        if !progress(0, "") {
            return Err("Gallery export cancelled".into());
        }
        // All photos share the preset. Fail before reserving a destination
        // if its graphic is already missing, and check later pages again.
        if let Some((job, _)) = self.items.first() {
            job.check_gallery_watermark()?;
        }
        let folder = self.folder.clone();
        fs::create_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        self.write_pages(&mut progress).map_err(|e| format!("{e}. Incomplete gallery in {}", folder.display()))
    }

    fn write_pages(self, progress: &mut impl FnMut(usize, &str) -> bool) -> Result<Value, String> {
        let total = self.count();
        let mut index = pages::index(&self.labels, &self.title, &self.description);
        let mut warnings = BTreeSet::new();
        write(&self.folder, "gallery.css", pages::STYLE.as_bytes())?;
        for (i, (job, text)) in self.items.into_iter().enumerate() {
            let n = i + 1;
            let name = format!("photo-{n}.{}", self.extension);
            if !progress(i, &name) {
                return Err("Gallery export cancelled".into());
            }
            let picture = crate::guard::catch("exporting a gallery photo", || {
                if i > 0 {
                    job.check_gallery_watermark()?;
                }
                job.gallery_picture()
            })??;
            if !progress(i, &name) {
                return Err("Gallery export cancelled".into());
            }
            warnings.extend(picture.warnings);
            write(&self.folder, &name, &picture.image)?;
            write(&self.folder, &format!("thumb-{n}.jpg"), &picture.thumb)?;
            let page = pages::photo(&self.labels, &self.title, &text, &name, n, total, self.download);
            write(&self.folder, &format!("photo-{n}.html"), page.as_bytes())?;
            index.push_str(&pages::tile(n, &text.title));
        }
        if !progress(total, "index.html") {
            return Err("Gallery export cancelled".into());
        }
        index.push_str("</ol></main></body></html>\n");
        write(&self.folder, "index.html", index.as_bytes())?;
        Ok(json!({"path": self.folder, "index": self.folder.join("index.html"), "photos": total, "warnings": warnings}))
    }
}
