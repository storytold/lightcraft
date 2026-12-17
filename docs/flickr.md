# Sharing to Flickr

LightCraft shares chosen photos to a Flickr account (File ▸ Share ▸ Flickr…, or the share button in the top bar),
rendered with their edits. It is a one-way upload for
showcasing work, not a publish service: LightCraft doesn't remember what it uploaded, so an edited photo isn't
republished and nothing on Flickr is changed or deleted afterwards (see `LRC-LIB-PUBLISH` in
[parity-checklist.md](parity-checklist.md)).

## For photographers

1. **An API key.** Flickr gives every app that talks to it a key and a secret, and you use your own (free; no build
   of LightCraft carries one). **Settings ▸ Accounts** walks you through it: *Open Flickr's API Key Page* opens
   <https://www.flickr.com/services/apps/create/noncommercial/> (any app name will do), then paste the key and its
   secret and click **Continue**.
2. **Sign in.** Continue goes straight on: Flickr's approval page opens in your browser. Approve LightCraft (it asks
   to upload, nothing more), then paste the code Flickr shows (like `123-456-789`) into the Code field; it is sent as
   soon as it is complete. LightCraft never sees your Flickr password. While an upload runs, the sign-in can't be changed.
3. **Upload.** Select photos, then **File ▸ Share ▸ Flickr…** (or right-click a photo ▸ **Share ▸ Share to Flickr…**,
   in Develop, the grid or the filmstrip):
   - **Size**: 1024, 2048 (default) or 4096 px on the long edge, or full size; never enlarged.
   - **Quality**: JPEG quality, 90 by default.
   - **Visibility**: public, friends, family, friends & family, or only you.
   - **Keywords as tags**, **caption as description** (both on by default). Tags are the keywords the exported file
     carries: a keyword whose *Include on Export* is off is never sent, and a nested keyword goes by its own name
     (with its containing keywords and synonyms when their options say so).
   - **Title** and **Description**: what the photos go up with on Flickr, so there's nothing to fix on flickr.com
     afterwards. For one photo they start as its title (else its file name) and caption (the caption only while
     *Caption as description* is on); edit them freely. For several
     photos they start empty: left empty, each photo goes up with its own title (else its file name) and caption;
     typed in, the text goes with every photo. A typed description is sent even when *Caption as description* is off.
   - **Remove location info** (on by default): GPS is left out of the file, so the photo isn't placed on Flickr's map.
     Turn it off to share where it was taken.
   - **Hide from public searches**.
   - **Album**: one of your Flickr albums to put the photos in, **New Album…** to make one (type its name), or None
     (the default every time the dialog opens). The list is read from Flickr when the dialog opens. Flickr makes an
     album around one of your photos, so a new album is made right after the first photo goes up, with that photo as
     its cover, and the others join it. A photo that uploads but can't be added to the album still counts as
     uploaded; the toast says how many weren't added, or why the new album couldn't be made.

   The dialog uploads the photos it was opened for, to the account it was opened under: if another account signs in
   while it is open, OK refuses and asks you to share again.

   The upload runs in the background with a row in the activity stack (✕ stops it after the current photo: the
   photo on its way is finished, so the results always say whether it went up). A toast says how many went up. If
   Flickr's answer for a photo was lost, the photo may be on Flickr all the same: the toast says so, and to check your
   photostream before sharing it again. Photos are rendered like an export (sRGB JPEG, sharpened for screen), so they
   look as they do in LightCraft. While an upload runs no sign-in starts or finishes, and while a sign-in step is
   under way no upload starts.

The sign-in is kept on this computer, in `flickr.json` in LightCraft's settings folder (Windows
`%APPDATA%\LightCraft`, macOS `~/Library/Application Support/LightCraft`, Linux `~/.config/lightcraft`), not in a
library. On Unix the file is readable by you only. Sign Out forgets it; Forget Key removes your API key. A
`--memory` session keeps a sign-in only until it quits. If Flickr stops accepting the sign-in (you revoked
LightCraft's access on Flickr, or the key changed), the upload stops and asks you to sign in again.

Free Flickr accounts hold a limited number of photos; Flickr refuses uploads past it (error 6).

## For agents and scripts

The same commands run in the app (through the control channel, in the background), in `lightcraft-cli run` and
over MCP (`lightcraft-cli mcp`, synchronously):

| Command | Params | Result |
|---|---|---|
| `flickr.status` | — | `{hasKey, ownKey, signedIn, username, fullname, userNsid, pending, saved, problem?, lastUpload?}` |
| `flickr.setApiKey` | `{key, secret}`, both text (both `""`: forget the key) | status; a different key signs out |
| `flickr.signIn` | — | `{authorizeUrl}`: open it, approve, then… (in the app: `{started: true}`, see below) |
| `flickr.completeSignIn` | `{code}` | status, signed in and saved (in the app: `{started: true}`, see below) |
| `flickr.cancelSignIn` / `flickr.signOut` | — | status |
| `flickr.albums` | — | `{albums: [{id, title, photos}]}`, as arranged on Flickr |
| `flickr.upload` | `{ids?, longEdge?, quality?, privacy?, hidden?, tags?, description?, title?, descriptionText?, removeLocation?, album?, newAlbum?}` (`album` or `newAlbum`, not both) | `{total, uploaded, failed, unconfirmed, albumFailed, cancelled, signInNeeded, album, createdAlbum?, albumCreateError?, photos: [{photo, file, photoId, url, albumError?} \| {photo, file, error, unconfirmed}]}` |

`unconfirmed` counts the failed photos whose answer was lost (each marked `unconfirmed: true`): Flickr may have them
all the same, so check the photostream before uploading them again.

`flickr.upload` without `privacy` uploads privately (only the account sees the photos): a script or agent that means
to share publicly says `"privacy": "public"`. The upload dialog always sends the visibility chosen in it.

At most 500 photos per upload. In the app, `flickr.upload` returns `{background: true, total}` at once; poll
`ui.inspect` → `flickr` (or `activity.list`, kind `upload`). `flickr.albums` likewise returns `{started: true}` and
reads the list on a worker thread; it appears in `ui.inspect` → `flickr.albums` (`albumsLoading`, `albumsError`).

The sign-in steps run in the background in the app too: `flickr.signIn` and `flickr.completeSignIn` return
`{started: true}` at once, not the results above. Poll `ui.inspect` → `flickr`: `busy` is set while Flickr is being
contacted, `authorizeUrl` appears once step 1 is done (the app also opens it in the browser), and `error` says why a
step failed. `flickr.status` → `signedIn` turns true when the code is accepted. The CLI and MCP answer synchronously,
as in the table.

## For maintainers

- `crates/flickr` (`lightcraft-flickr`, L1): OAuth 1.0a request signing (HMAC-SHA1, RustCrypto `hmac` + `sha1`),
  Flickr's out-of-band sign-in, signed `multipart/form-data` uploads to `up.flickr.com` (every field but the photo
  signed), retries only when Flickr certainly didn't take the request (no connection, HTTP 429 / 503, Flickr 105 / 106; a lost
  answer after the photo was sent is reported, never retried, so a retry can't upload a photo twice), the account file. It
  speaks HTTPS through `lightcraft-fetch` (pure Rust rustls), so there is no C. Tests run against a local stand-in
  that checks each signature; the signer is also checked against the OAuth specification's worked example.
- `crates/engine/src/flickr.rs`: the session's account, `prepare_upload` (catalog → export jobs + title, caption,
  keywords) and `UploadJob::run` (render, upload; runs without the session). Commands in `cmd/flickr.rs`.
- `crates/ui-egui/src/flickr.rs`: the app runs the network steps on worker threads (`tasks::spawn` for sign-in,
  an upload task with an activity row); `panels/flickr.rs` is the Settings tab.
- **No built-in API key**: a key's secret compiled into a desktop binary can be read out of it, so every user enters
  their own (Settings ▸ Accounts, or `flickr.setApiKey`); it is kept with the account, outside the library.
- Albums are Flickr photosets: `flickr.photosets.getList` (signed `GET` to `api.flickr.com/services/rest/`, 500 per
  page), `flickr.photosets.addPhoto` (signed form `POST`) after each upload ("already in the album" is fine) and
  `flickr.photosets.create`, which needs a primary photo the account owns: it is called once, after the first upload.
- Not done: publish collections (remember what was uploaded, republish edited photos, delete on Flickr), other
  services, a localhost callback instead of copying the code.
