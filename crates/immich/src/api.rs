//! The calls v1 needs, in terms of [`lightcraft_fetch::http`]: ping, version, paged search,
//! albums, download. Every path is built from the user's base URL, so a server on a LAN address,
//! on a Tailscale name or behind a reverse-proxied prefix is the same code.
//!
//! Responses deserialize into `Option`-heavy, unknown-field-tolerant structs: an older or newer 3.x
//! server that omits (or adds) a field is a `None`, never a decode failure. A JSON answer we cannot
//! read becomes [`Error::Api { status: 0, .. }`], because the server did answer.

use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

use crate::error::Error;
use lightcraft_fetch::http::{self, Limits as HttpLimits, Response, Url};

/// Timeouts and caps for every call made through one [`Client`].
#[derive(Clone, Debug)]
pub struct Limits {
    pub connect: Duration,
    pub stall: Duration,
    /// Cap on one JSON answer (a page of results is tens of kilobytes).
    pub max_json: u64,
    /// Cap on one downloaded original.
    pub max_download: u64,
    /// Cap on one downloaded thumbnail (a screen-sized JPEG is far under this).
    pub max_thumb: u64,
    /// Cap on pages one `album_assets` call may request.
    pub max_album_pages: u32,
    /// Cap on assets one `album_assets` call may collect.
    pub max_album_assets: usize,
    /// Cap on the asset data and duplicate-page index one `album_assets` call may retain.
    pub max_album_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            stall: Duration::from_secs(30),
            max_json: 8 * 1024 * 1024,
            max_download: 4 * 1024 * 1024 * 1024,
            max_thumb: 32 * 1024 * 1024,
            max_album_pages: 10_000,
            max_album_assets: 1_000_000,
            max_album_bytes: 256 * 1024 * 1024,
        }
    }
}

/// What `GET /server/version` reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ServerVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for ServerVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The part of an asset's EXIF record the import sizes its progress with. The record is optional
/// on older servers, and `fileSizeInByte` is nullable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExifInfo {
    #[serde(alias = "file_size_in_byte")]
    pub file_size_in_byte: Option<u64>,
}

/// An asset, as far as browsing and importing care. Immich's JSON is camelCase; the snake_case
/// aliases are for servers and proxies that spell it the other way. Fields other servers omit are
/// `None`; fields we do not use (people, thumbnails, stacked siblings) are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    /// Content hash, hex — the same value a LightCraft catalog stores for the same photo.
    pub checksum: String,
    #[serde(alias = "original_file_name")]
    pub original_file_name: String,
    #[serde(alias = "file_created_at")]
    pub file_created_at: Option<String>,
    #[serde(alias = "is_favorite")]
    pub is_favorite: bool,
    /// 1–5 where the owner rated it; the rating filter itself is deprecated server-side since 3.2.
    pub rating: Option<u32>,
    pub visibility: Option<String>,
    #[serde(alias = "library_id")]
    pub library_id: Option<String>,
    /// `IMAGE`, `VIDEO`, `AUDIO` or `OTHER`; `None` on servers that omit it.
    #[serde(rename = "type", alias = "asset_type")]
    pub asset_type: Option<String>,
    #[serde(alias = "exif_info")]
    pub exif_info: Option<ExifInfo>,
}

impl Asset {
    /// Whether the import may take this asset: an explicit `IMAGE`, or a server too old to say.
    /// An explicit `VIDEO`/`AUDIO`/`OTHER` is not a photo.
    pub fn is_image(&self) -> bool {
        self.asset_type.as_deref().is_none_or(|t| t == "IMAGE")
    }

    /// The size the whole-run byte total uses, when the server's EXIF record has one.
    pub fn file_size_in_byte(&self) -> Option<u64> {
        self.exif_info.as_ref()?.file_size_in_byte
    }
}

/// An album, as far as choosing a publish target cares.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Album {
    pub id: String,
    #[serde(alias = "album_name")]
    pub album_name: String,
    #[serde(alias = "asset_count")]
    pub asset_count: u32,
}

/// What to browse for. Empty fields are simply not sent.
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    pub album_ids: Vec<String>,
    pub tag_ids: Vec<String>,
    pub is_favorite: Option<bool>,
    /// 1–5 (the server deprecates the filter in 3.2 but still honours it).
    pub rating: Option<u32>,
    pub checksum: Option<String>,
    /// ISO 8601 file-creation range, for browsing by the date the photo was taken.
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    /// ISO 8601, for incremental imports.
    pub updated_after: Option<String>,
    /// `"IMAGE"` / `"VIDEO"`, as the server spells them.
    pub asset_type: Option<String>,
    /// 1-based. We page by number rather than by the server's `nextPage` token, whose shape has
    /// moved around across 3.x.
    pub page: u32,
    pub page_size: u32,
}

impl SearchQuery {
    fn body(&self) -> serde_json::Value {
        let page = if self.page == 0 { 1 } else { self.page };
        let size = self.page_size.clamp(1, 1000);
        let mut q = serde_json::Map::new();
        if !self.album_ids.is_empty() {
            q.insert("albumIds".into(), serde_json::json!(self.album_ids));
        }
        if !self.tag_ids.is_empty() {
            q.insert("tagIds".into(), serde_json::json!(self.tag_ids));
        }
        if let Some(f) = self.is_favorite {
            q.insert("isFavorite".into(), serde_json::json!(f));
        }
        if let Some(r) = self.rating.filter(|r| (1..=5).contains(r)) {
            q.insert("rating".into(), serde_json::json!(r));
        }
        if let Some(c) = &self.checksum {
            q.insert("checksum".into(), serde_json::json!(c));
        }
        // Immich's `createdAfter`/`createdBefore` filter the upload timestamp (`createdAt`); the
        // photo-date filter the UI labels "From"/"To" is `takenAfter`/`takenBefore` (fileCreatedAt).
        if let Some(d) = &self.created_after {
            q.insert("takenAfter".into(), serde_json::json!(d));
        }
        if let Some(d) = &self.created_before {
            q.insert("takenBefore".into(), serde_json::json!(d));
        }
        if let Some(d) = &self.updated_after {
            q.insert("updatedAfter".into(), serde_json::json!(d));
        }
        if let Some(t) = &self.asset_type {
            q.insert("type".into(), serde_json::json!(t));
        }
        q.insert("withStacked".into(), serde_json::json!(true));
        // The import sizes its whole-run byte progress from `exifInfo.fileSizeInByte`.
        q.insert("withExif".into(), serde_json::json!(true));
        q.insert("page".into(), serde_json::json!(page));
        q.insert("size".into(), serde_json::json!(size));
        serde_json::Value::Object(q)
    }
}

/// One page of results.
#[derive(Clone, Debug)]
pub struct Paged<T> {
    pub items: Vec<T>,
    /// 1-based, the page these items came from.
    pub page: u32,
    /// The server sent a `nextPage` cursor, or the page came back full; the caller asks for the
    /// next page and stops when neither holds.
    pub maybe_more: bool,
}

/// `/search/metadata` answers `assets` as a page object `{total, count, items, nextPage}`
/// (current servers) or as a bare array (older ones). Both mean the same page here.
#[derive(Deserialize, Default)]
struct SearchResponse {
    #[serde(default)]
    assets: AssetsAnswer,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AssetsAnswer {
    Paged {
        #[serde(default)]
        items: Vec<Asset>,
        /// A page cursor (a number or a string); only its presence matters.
        #[serde(default, rename = "nextPage")]
        next_page: Option<serde_json::Value>,
    },
    Plain(Vec<Asset>),
}

impl Default for AssetsAnswer {
    fn default() -> Self {
        AssetsAnswer::Plain(Vec::new())
    }
}

impl AssetsAnswer {
    /// The page's items, and whether the server says another page follows.
    fn into_page(self) -> (Vec<Asset>, bool) {
        match self {
            AssetsAnswer::Paged { items, next_page } => (items, next_page.is_some()),
            AssetsAnswer::Plain(v) => (v, false),
        }
    }
}

#[derive(Deserialize)]
struct Ping {
    res: String,
}

/// One Immich server, as configured by the user: its URL and the key they created for themselves.
pub struct Client {
    base: Url,
    api_key: String,
    limits: Limits,
    cancel: Arc<AtomicBool>,
}

/// How many same-origin redirects one call may follow (an added `/api`, a trailing slash) before
/// the server is asked to mean one address. The origin — scheme, host and port — must stay the
/// same, so the API key never travels in cleartext or to a server the user did not name.
const MAX_REDIRECTS: usize = 4;

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is never formatted, not even truncated.
        f.debug_struct("Client").field("base", &self.base.display()).field("api_key", &"[redacted]").field("limits", &self.limits).finish()
    }
}

/// Parse and validate the address a user configured, without making a request. `Client::new`
/// uses this same check, so a settings command never saves an address the client will reject.
pub fn validate_base_url(base_url: &str) -> Result<(), Error> {
    parse_base_url(base_url).map(|_| ())
}

/// Whether requests to `base_url`, the API key with them, cross a network unencrypted: an `http://` address other
/// than `localhost` or a loopback address. This computer's own address on the network counts as any other: it can belong
/// to another computer tomorrow. `false` for an address that can't be used (yet: it may be half typed).
#[must_use]
pub fn sends_key_unencrypted(base_url: &str) -> bool {
    let loopback = |host: &str| {
        let host = host.strip_suffix('.').unwrap_or(host);
        host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|address| address.to_canonical().is_loopback())
    };
    parse_base_url(base_url).is_ok_and(|url| !url.tls && !loopback(&url.host))
}

fn parse_base_url(base_url: &str) -> Result<Url, Error> {
    let base = Url::parse(base_url).map_err(|e| Error::Transport(e.to_string()))?;
    if base.path.contains('?') {
        // every endpoint path is built on this base, so a query would land mid-path
        // (`/api?source=desktop/api/…`); the user means the address alone
        return Err(Error::Transport("the server address must not include a query — enter just the address, and any path prefix".into()));
    }
    Ok(base)
}

impl Client {
    /// `base_url` is what the user typed (with or without a trailing `/api`), `api_key` a key from
    /// Immich's Settings > API keys.
    pub fn new(base_url: &str, api_key: &str, limits: Limits) -> Result<Client, Error> {
        let base = parse_base_url(base_url)?;
        if api_key.is_empty() || api_key.len() > 200 || api_key.chars().any(|c| c.is_control()) {
            return Err(Error::Unauthorized);
        }
        Ok(Client { base, api_key: api_key.to_string(), limits, cancel: Arc::new(AtomicBool::new(false)) })
    }

    /// The cancel flag the client checks on every transfer; a long-running job adopts it into the
    /// activity stack, so the stack's ✕, `activity.cancel` and `set_cancelled` all set one flag.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// The base URL, without the key.
    #[must_use]
    pub fn server(&self) -> String {
        self.base.display()
    }

    /// Raise or clear the cancel flag; in-flight transfers stop at the next chunk.
    pub fn set_cancelled(&self, on: bool) {
        self.cancel.store(on, Ordering::Relaxed);
    }

    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn limits(&self) -> HttpLimits<'_> {
        HttpLimits { connect: self.limits.connect, stall: self.limits.stall, cancel: &self.cancel, deadline: None }
    }

    /// `<base>/api<path>`, honouring a reverse-proxied prefix and tolerating a base URL the user
    /// already ended in `/api`.
    fn url(&self, rest: &str) -> Url {
        let root = self.base.path.trim_end_matches('/');
        let root = root.strip_suffix("/api").unwrap_or(root);
        let mut u = self.base.clone();
        u.path = format!("{root}/api{rest}");
        u
    }

    fn headers(&self, content_type: Option<&str>) -> Vec<(&'static str, String)> {
        let mut h = vec![("x-api-key", self.api_key.clone())];
        if let Some(ct) = content_type {
            h.push(("Content-Type", ct.to_string()));
        }
        h
    }

    fn send(&self, method: &str, rest: &str, body: Option<&[u8]>, content_type: Option<&str>) -> Result<Response, Error> {
        let mut url = self.url(rest);
        // a 303 asks every method to become a bodyless GET (RFC 9110 §15.4.4) — a proxy answering
        // a search with a 303 must get a GET, not a repeat of the POST
        let mut method = method;
        let (mut body, mut content_type) = (body, content_type);
        let mut redirects = 0;
        loop {
            let mut resp = http::request(method, &url, &self.headers(content_type), body, &self.limits()).map_err(|e| self.http_error(e))?;
            // A proxied Immich often answers with a redirect: an added /api prefix, a missing
            // trailing slash. Follow it — but only to the exact same origin (scheme, host and
            // port): an https → http downgrade or a hop to another port would re-send the API
            // key in cleartext or to a server the user did not name.
            let location = match resp.status {
                301 | 302 | 303 | 307 | 308 => resp.header("location").map(str::to_string),
                _ => None,
            };
            let Some(location) = location else {
                if (200..300).contains(&resp.status) {
                    return Ok(resp);
                }
                return Err(self.error_from(&mut resp, rest));
            };
            if redirects >= MAX_REDIRECTS {
                return Err(Error::Api { status: resp.status, message: "the server keeps redirecting — add it with its final address".into() });
            }
            redirects += 1;
            let next = url.join(&location).map_err(|e| self.http_error(e))?;
            if next.tls != url.tls || next.host != url.host || next.port != url.port {
                return Err(Error::Api {
                    status: resp.status,
                    message: format!(
                        "the server redirected to {}, a different scheme, host or port — add the server with its final address instead",
                        self.redact(&location)
                    ),
                });
            }
            if resp.status == 303 {
                (method, body, content_type) = ("GET", None, None);
            }
            url = next;
        }
    }

    /// The API key, hidden in any text that came back from the server or a proxy (an error can
    /// reflect the key back — a rejected redirect, a debugging server): the key never appears in
    /// dialog state, control answers or logs, even quoted.
    fn redact(&self, text: &str) -> String {
        if self.api_key.is_empty() {
            return text.to_string();
        }
        text.replace(&self.api_key, "[redacted]")
    }

    /// An HTTP failure can quote server bytes too (a bad response header, a chunk size), so it
    /// gets the same redaction before it leaves the client.
    fn http_error(&self, error: http::HttpError) -> Error {
        match Error::from(error) {
            Error::Transport(text) => Error::Transport(self.redact(&text)),
            other => other,
        }
    }

    /// Turn a non-2xx answer into an error, quoting the server's own message when it sent one —
    /// with the API key redacted, in case the server (or a proxy) reflected it back.
    fn error_from(&self, resp: &mut Response, what: &str) -> Error {
        let status = resp.status;
        if status == 404 {
            return Error::NotFound(self.redact(what));
        }
        if matches!(status, 401 | 403) {
            return Error::Unauthorized;
        }
        // An error body we cannot read (over the cap, truncated) is itself the news: report the
        // read failure rather than pretending the server gave no explanation. Its text can quote
        // server bytes (a bad chunk size), so it gets the same redaction as an error body.
        let body = match http::read_all(resp, self.limits.max_json, &self.limits()) {
            Ok(body) => body,
            Err(e) => {
                let read = self.http_error(e);
                if matches!(read, Error::Cancelled) {
                    return Error::Cancelled;
                }
                return Error::Api { status, message: self.redact(&format!("could not read the server's error response: {read}")) };
            }
        };
        let text = self.redact(&String::from_utf8_lossy(&body));
        let quoted = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| ["message", "error", "detail"].iter().find_map(|k| v.get(*k).and_then(json_message)));
        let message = quoted
            .or_else(|| if is_message(&text) { Some(text.trim().to_string()) } else { None })
            .or_else(|| (300..400).contains(&status).then(|| "a redirect without a Location header — check the server address".to_string()))
            .unwrap_or_else(|| "the server gave no explanation".to_string());
        // `serde_json` decodes escapes after the raw body was redacted: a server can spell the
        // key as `\u006bey`. Redact the decoded message too before it leaves the client.
        let message = self.redact(&message);
        match status {
            401 | 403 => Error::Unauthorized,
            _ => Error::Api { status, message },
        }
    }

    /// GET a JSON answer into `T`.
    fn get_json<T: serde::de::DeserializeOwned>(&self, rest: &str) -> Result<T, Error> {
        let mut resp = self.send("GET", rest, None, None)?;
        self.json(&mut resp)
    }

    fn json<T: serde::de::DeserializeOwned>(&self, resp: &mut Response) -> Result<T, Error> {
        let body = http::read_all(resp, self.limits.max_json, &self.limits()).map_err(|e| self.http_error(e))?;
        // (serde quotes the value it could not use, so a reflected key is redacted here as well)
        serde_json::from_slice(&body)
            .map_err(|e| Error::Api { status: 0, message: self.redact(&format!("the server's answer was not the JSON we expected: {e}")) })
    }

    /// `GET /server/ping` — is it Immich, and is the URL right.
    pub fn ping(&self) -> Result<String, Error> {
        let p: Ping = self.get_json("/server/ping")?;
        Ok(p.res)
    }

    /// `GET /server/version`. Show it when something does not work; it is the first question.
    pub fn version(&self) -> Result<ServerVersion, Error> {
        self.get_json("/server/version")
    }

    /// `POST /search/metadata`, one page. The search DTO is the body itself — current servers
    /// ignore anything nested under a `query` key (they answer, unfiltered, which is worse than
    /// an error).
    pub fn search(&self, query: &SearchQuery) -> Result<Paged<Asset>, Error> {
        let body = serde_json::to_vec(&query.body()).map_err(|e| Error::Api { status: 0, message: e.to_string() })?;
        let mut resp = self.send("POST", "/search/metadata", Some(&body), Some("application/json"))?;
        let page: SearchResponse = self.json(&mut resp)?;
        let (assets, next_page) = page.assets.into_page();
        let got = assets.len() as u64;
        let size = u64::from(query.page_size.clamp(1, 1000));
        Ok(Paged { items: assets, page: if query.page == 0 { 1 } else { query.page }, maybe_more: next_page || got >= size })
    }

    /// Every album (`GET /albums`).
    pub fn albums(&self) -> Result<Vec<Album>, Error> {
        self.get_json("/albums")
    }

    /// Heap and inline bytes one asset retains in an album listing.
    fn asset_retained_bytes(asset: &Asset) -> usize {
        let optional = |s: &Option<String>| s.as_ref().map_or(0, |s| s.capacity());
        std::mem::size_of::<Asset>()
            .saturating_add(asset.id.capacity())
            .saturating_add(asset.checksum.capacity())
            .saturating_add(asset.original_file_name.capacity())
            .saturating_add(optional(&asset.file_created_at))
            .saturating_add(optional(&asset.visibility))
            .saturating_add(optional(&asset.library_id))
            .saturating_add(optional(&asset.asset_type))
    }

    /// What one page adds to the listing and to the repeated-page index. `ids` is cloned from the
    /// page, so its allocation is retained in addition to the assets' own strings.
    fn page_retained_bytes(items: &[Asset], ids: &[String]) -> usize {
        let assets = items.iter().fold(0usize, |n, a| n.saturating_add(Self::asset_retained_bytes(a)));
        let id_strings = ids.iter().fold(0usize, |n, id| n.saturating_add(id.capacity()));
        assets
            .saturating_add(id_strings)
            .saturating_add(ids.len().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(std::mem::size_of::<Vec<String>>())
            .saturating_add(std::mem::size_of::<u64>())
    }

    /// The assets of one album, paged through the metadata search (`POST /search/metadata` with
    /// `albumIds`): the server's `GET /albums/{id}/assets` route is gone in 3.x, and the search is
    /// the supported way to list an album's assets.
    pub fn album_assets(&self, album_id: &str) -> Result<Vec<Asset>, Error> {
        let mut query = SearchQuery { page: 1, page_size: 1000, ..Default::default() };
        query.album_ids.push(album_id.to_string());
        let mut assets = Vec::new();
        let mut seen_pages = HashSet::new();
        let mut pages = 0u32;
        let mut retained = 0usize;
        loop {
            if pages >= self.limits.max_album_pages {
                return Err(Error::Limit(format!("the album has more than {} pages; stopped the import", self.limits.max_album_pages)));
            }
            let page = self.search(&query)?;
            pages = pages.saturating_add(1);
            // A broken or hostile server that always answers with the same full page would
            // otherwise keep this loop appending forever. Remember the ordered ids of each page.
            let ids: Vec<String> = page.items.iter().map(|a| a.id.clone()).collect();
            if seen_pages.contains(&ids) {
                return Err(Error::Api {
                    status: 0,
                    message: format!("the server repeated a page of album assets after {} assets; stopped the import", assets.len()),
                });
            }
            // Bound the aggregate, not just one response: distinct short pages can otherwise keep
            // both collections growing until the process runs out of memory.
            if assets.len().saturating_add(page.items.len()) > self.limits.max_album_assets {
                return Err(Error::Limit(format!("the album has more than {} assets; stopped the import", self.limits.max_album_assets)));
            }
            let page_bytes = Self::page_retained_bytes(&page.items, &ids);
            if retained.saturating_add(page_bytes) > self.limits.max_album_bytes {
                return Err(Error::Limit(format!(
                    "the album's asset list passed the {}-byte memory limit; stopped the import",
                    self.limits.max_album_bytes
                )));
            }
            seen_pages.insert(ids);
            assets.extend(page.items);
            retained = retained.saturating_add(page_bytes);
            // A short page is only the end when the server sent no nextPage cursor.
            if !page.maybe_more {
                return Ok(assets);
            }
            query.page = query.page.saturating_add(1);
        }
    }

    /// `GET /assets/{id}/original` into `out`, at most `max_download` bytes, reporting bytes so far
    /// and the announced total (0 when the server did not say) to `progress`. Returns the number
    /// of bytes written.
    pub fn download_original<W: Write>(&self, asset_id: &str, out: &mut W, mut progress: impl FnMut(u64, u64)) -> Result<u64, Error> {
        let rest = format!("/assets/{}/original", encode_segment(asset_id)?);
        let mut resp = self.send("GET", &rest, None, None)?;
        if let Some(n) = resp.content_length().filter(|n| *n > self.limits.max_download) {
            return Err(Error::Limit(format!("this photo is {n} bytes, over the {}-byte limit", self.limits.max_download)));
        }
        let total = resp.content_length().unwrap_or(0);
        let mut done: u64 = 0;
        let mut buf = [0u8; 128 * 1024];
        loop {
            let n = resp.read(&mut buf, &self.limits()).map_err(|e| self.http_error(e))?;
            if n == 0 {
                return Ok(done);
            }
            let next = done.saturating_add(n as u64);
            if next > self.limits.max_download {
                return Err(Error::Limit(format!("the download passed the {}-byte limit", self.limits.max_download)));
            }
            out.write_all(buf.get(..n).unwrap_or_default()).map_err(|e| Error::Transport(format!("could not write the download: {e}")))?;
            done = next;
            progress(done, total);
        }
    }

    /// `GET /assets/{id}` — one asset's record (name, creation date, rating): the cheap way to
    /// label an asset id that came from a search done earlier or from elsewhere.
    pub fn asset(&self, id: &str) -> Result<Asset, Error> {
        self.get_json(&format!("/assets/{}", encode_segment(id)?))
    }

    /// `GET /assets/{id}/thumbnail?size=…` into `out`, capped by `max_thumb`. `size` is one of
    /// the server's sizes (e.g. `"preview"`); an unknown one is the server's `Api` error, not ours.
    pub fn thumbnail<W: Write>(&self, id: &str, size: &str, out: &mut W, mut progress: impl FnMut(u64)) -> Result<u64, Error> {
        let rest = format!("/assets/{}/thumbnail?size={}", encode_segment(id)?, encode_segment(size)?);
        let mut resp = self.send("GET", &rest, None, None)?;
        if let Some(n) = resp.content_length().filter(|n| *n > self.limits.max_thumb) {
            return Err(Error::Limit(format!("this thumbnail is {n} bytes, over the {}-byte limit", self.limits.max_thumb)));
        }
        let mut done: u64 = 0;
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = resp.read(&mut buf, &self.limits()).map_err(|e| self.http_error(e))?;
            if n == 0 {
                return Ok(done);
            }
            let next = done.saturating_add(n as u64);
            if next > self.limits.max_thumb {
                return Err(Error::Limit(format!("the thumbnail passed the {}-byte limit", self.limits.max_thumb)));
            }
            out.write_all(buf.get(..n).unwrap_or_default()).map_err(|e| Error::Transport(format!("could not write the thumbnail: {e}")))?;
            done = next;
            progress(done);
        }
    }
}

/// A server's `message`/`error`/`detail` value: Immich's validation failures are an array of
/// strings, which belong together in one line.
fn json_message(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(items) => {
            let parts: Vec<&str> = items.iter().filter_map(|item| item.as_str()).collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        _ => None,
    }
}

/// Is this the whole answer worth showing, rather than an HTML error page?
fn is_message(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.len() < 300 && !t.starts_with('<')
}

/// Percent-encode one path segment (ids come from a server, names from users). A segment that is
/// exactly `.` or `..` is refused — it would step out of the API path on the server.
fn encode_segment(s: &str) -> Result<String, Error> {
    if s == "." || s == ".." {
        return Err(Error::Api { status: 0, message: format!("`{s}` is not a valid id") });
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() {
        return Ok("~".to_string());
    }
    Ok(out)
}
