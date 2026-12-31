# Hosting LightCraft for the web

> **Experimental.** The browser version keeps its library (catalog and imported photos) in the
> browser's own storage for the site. Browsers may clear that storage (site data cleared,
> private windows, storage pressure when persistent storage isn't granted). Tell your users to
> keep their original photos elsewhere and to use **File ▸ Back Up Library…**. See
> `docs/web.md` in the source for details.

`lightcraft-web-<version>.zip` (from the GitHub release, or `packaging/web/package.sh`) holds a
static site in `lightcraft-web-<version>/`:

| File | What it is |
|---|---|
| `index.html` | The page. It loads everything through relative URLs. |
| `asset-lightcraft_web.<hash>.js` | wasm-bindgen glue (generated, ES module) |
| `asset-lightcraft_web_bg.<hash>.wasm` | The app, about 13 MB (about 3 MB with brotli) |
| `asset-worker.<hash>.js` | Starts the render workers (each runs the same module) |
| `asset-lightcraft_zh_hans.<hash>.otf` | Simplified Chinese UI font, included when built with `CRAFT_FONTS_DIR` |
| `OFL-noto-sans-cjk-sc.txt` | The bundled Chinese font's SIL Open Font License |
| `fonts/ui/` | Fonts for more scripts, fetched when text needs them; included when built with `CRAFT_FONTS_DIR` |
| `*.gz`, `*.br` | Precompressed copies of the files above (optional to serve) |
| `_headers`, `.htaccess` | Sample header rules for Netlify/Cloudflare Pages and Apache |

There is no server-side code. Upload the folder's contents anywhere that serves static files.

## Any path works

All URLs in `index.html` are relative, so the site works at a domain root
(`https://example.com/`), under a prefix (`https://example.com/tools/lightcraft/`) and from a
CDN bucket.

## Required server settings

- **MIME type:** serve `.wasm` as `application/wasm`. Browsers refuse to stream-compile it under
  any other type, and the app then loads slowly or not at all. Serve `.js` as `text/javascript`.
  Most hosts already do both. For nginx, check that `mime.types` has `application/wasm wasm;`.
- **Compression:** turn on gzip or Brotli for `.wasm`, `.js` and `.html`, or serve the
  precompressed `.br` / `.gz` files with `Content-Encoding` (nginx `brotli_static` /
  `gzip_static`). That takes the download from about 13 MB to about 3–5 MB.
- **Caching:** revalidate the page (`/` and `index.html`) and the on-demand `fonts/ui/` files with
  `Cache-Control: no-cache`. Reserve `asset-*` for files named by the SHA-256 hash of their contents;
  serve them with `Cache-Control: public, max-age=31536000, immutable`. Adjust the sample `_headers`
  paths if hosting under a prefix. Deploy new assets before replacing the page and keep old assets
  available for tabs still running an earlier version.
- **HTTPS:** browser storage for the library (OPFS), module workers and the clipboard need a
  secure context: `https://`, or `http://localhost` for testing. The app can't be opened from
  `file://`.
- **Isolation headers are optional.** The current build doesn't use `SharedArrayBuffer`, so
  `Cross-Origin-Opener-Policy` / `Cross-Origin-Embedder-Policy` aren't needed (a future
  wasm-threads build will need them; `cargo xtask web --serve` already sends them). If your site
  sends COEP `require-corp`, also send `Cross-Origin-Resource-Policy: same-origin` (or
  `cross-origin` when the files live on a CDN) on the app's files.

nginx example:

```nginx
location /lightcraft/ {
    types { application/wasm wasm; text/javascript js; text/html html; }
    gzip_static on;          # serves the .gz copies
    # brotli_static on;      # with ngx_brotli: serves the .br copies
    add_header Cache-Control "no-cache";
    location /lightcraft/asset- {
        add_header Cache-Control "public, max-age=31536000, immutable";
    }
}
```

Local test: `python3 -m http.server 8765` inside the folder, then open http://localhost:8765/.

## Adding fonts

You can add fonts for the text LightCraft shows (album and file names, keywords) without rebuilding it. Put the font
files in `fonts/` next to `index.html` and list them in `fonts/manifest.txt`, one font per line, eight fields
separated by ` | ` (a space on each side; `#` starts a comment line). For Persian and Arabic text in Vazirmatn:

```
# family | style | file (relative to index.html) | scripts | licence | licence file | sha256 | source
Vazirmatn | Regular | fonts/vazirmatn/Vazirmatn-Regular.ttf | Arab | OFL-1.1 | fonts/vazirmatn/OFL.txt | <64 hex digits from sha256sum> | https://github.com/rastikerdar/vazirmatn
Vazirmatn | Bold | fonts/vazirmatn/Vazirmatn-Bold.ttf | Arab | OFL-1.1 | fonts/vazirmatn/OFL.txt | <64 hex digits from sha256sum> | https://github.com/rastikerdar/vazirmatn
```

This is the format of [craft-fonts](https://github.com/storytold/craft-fonts)' `fonts/manifest.txt`.

- **Scripts** are ISO 15924 codes, separated by commas: `Arab`, `Hebr`, `Deva`, `Laoo`… A font is downloaded the
  first time text needs one of its scripts, in place of LightCraft's own font for it. The first font listed for a
  script is used, then the next, then LightCraft's own for the characters they lack. Latin, Greek and Cyrillic (`Latn`, `Grek`, `Cyrl`)
  are drawn in Inter, and a font listed only for those is ignored. The Georgian interface is the exception: its rows take
  their height from the Georgian fonts, so LightCraft's own one and then one listed for `Geor` come before Inter there,
  and draw the Latin letters, digits and punctuation they have.
- **Supported codes:** `Arab`, `Armn`, `Beng`, `Deva`, `Ethi`, `Geor`, `Gujr`, `Guru`, `Hebr`, `Khmr`, `Knda`, `Laoo`,
  `Mlym`, `Mong`, `Mymr`, `Orya`, `Sinh`, `Syrc`, `Taml`, `Telu`, `Thaa`, `Thai` and `Tibt`; for Chinese, Japanese and
  Korean `Hans`, `Hant`, `Hant-HK`, `Jpan` and `Kore`, or their parts `Hani`, `Hira`, `Kana`, `Hang` and `Bopo`; `Zsym`
  (symbols), `Zmth` (mathematics) and `Zsye` (emoji). LightCraft loads no fonts for other scripts, such as Cherokee
  (`Cher`): their codes are skipped, and the console names them.
- **Styles** are `Regular`, `SemiBold` and `Bold`. A family listed only as `Regular` is used for bold text too.
- **Files** are `.ttf`, `.otf` or `.ttc` (`fonts/x.ttc#1` is the second font of a collection), not WOFF. The path stays
  inside the site: no `..`, no leading `/`, no other site, and no spaces or `%`.
- **sha256** is checked by the browser, which refuses a file that differs. Without a valid one the font is loaded
  unchecked, and the console says so.
- A line that can't be used is skipped, and the browser's console names it and the reason. At most 64 fonts are
  used, and a file larger than 256 KiB is not read. The page asks for the file once per start and doesn't wait longer than 1.5 seconds for it; without
  it nothing changes. Send `Cache-Control: no-cache` on it as well, so that a change shows at the next start.
- The scripts of the fonts built into LightCraft keep using those: Chinese (Simplified and Traditional), Japanese and
  Korean, which one font draws, and Thai, Hebrew and Georgian. A font listed for one of them is not downloaded until text
  has a character they lack, so most Korean or Traditional Chinese text never uses it; the console names the fonts
  listed only for Chinese, Japanese or Korean. Once it is there, a font listed for Korean or Traditional Chinese also
  draws the characters that the built-in one has. The built-in fonts have no bold style, so a listed font can draw their
  bold text once it is there, and is downloaded for the bold text of the Georgian interface.
- Letters join and read right to left within a word, but the words of a longer Persian, Arabic or Hebrew name are still
  placed from left to right. LightCraft's menus aren't translated into these languages.
- These fonts are for LightCraft's own interface. Text drawn into a photo or a slideshow (watermarks, titles) uses only
  the fonts built into LightCraft, without the joined letters of Arabic and Persian, and LightCraft has no font menus.

## Where users' data lives

Everything is stored in the browser, per site origin (scheme + host + port): the catalog and
preferences under `library/`, imported photos under `originals/`, thumbnails under `thumbs/`, in
the Origin Private File System, or IndexedDB where OPFS can't be written. Nothing is uploaded to
your server. Moving the app to another origin starts with an empty library there: users carry
their library over with **File ▸ Back Up Library…** and **File ▸ Restore Library from Backup…**.
One tab at a time can have the library open; a second tab shows a message instead.

## Embedding in a page (iframe)

```html
<iframe
  src="https://example.com/lightcraft/"
  title="LightCraft image editor"
  style="width: 100%; height: 720px; border: 0;"
  allow="fullscreen; clipboard-read; clipboard-write"
  allowfullscreen>
</iframe>
```

- The app fills the iframe and follows its size, so size the iframe and not the app.
- Keyboard shortcuts go to the iframe after the user clicks into it, as with any embedded app.
- **Cross-origin embeds** work, but browsers that partition or block third-party storage may
  give the embedded app separate or temporary storage: its library then differs from the one
  on the app's own site, or isn't kept between visits.
- **Sandboxed iframes** need at least
  `sandbox="allow-scripts allow-same-origin allow-downloads allow-popups allow-modals"`. Without
  `allow-same-origin` there's no storage; without `allow-downloads`, Export and Back Up Library
  (browser downloads) are blocked; without `allow-modals`, confirmations (restore, `?reset`)
  can't be shown and are treated as "no".
- Don't send `X-Frame-Options: DENY` or a `frame-ancestors` CSP that excludes the embedding page.

## Renderer and URL options

LightCraft draws its UI with WebGL2 (eframe's `glow` backend) and renders photos on the CPU in
Web Workers. A browser without WebGL2 gets a message in place of the app. URL options, also on
an iframe `src`:

| Option | Effect |
|---|---|
| `?workers=N` | Number of render workers (default: cores − 1, at most 4); `?workers=0` renders on the main thread |
| `?store=idb` | Keep the library in IndexedDB instead of OPFS |
| `?store=memory` | Throwaway library, including with `host=parent`; reloading loses photos and edits. See [browser storage and host messages](https://github.com/storytold/lightcraft/blob/main/docs/web.md). |
| `?reset` | Delete the library stored in this browser (asks first) |
