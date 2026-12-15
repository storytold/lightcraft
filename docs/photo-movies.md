# Photo movies: frames from the movie beside a photo

An iPhone's Live Photo is two files: a still (`IMG_1234.HEIC`) and a short movie (`IMG_1234.MOV`)
with the same name. LightCraft keeps them apart (the movie is not a library photo) but can pick any
frame of the movie and save it as a new photo.

**Photo ▸ Metadata ▸ Frame from Photo Movie…** opens a dialog with the frame the camera chose for the
still. Drag the slider, step by single frames (◀ ▶ or the arrow keys), or jump back to the camera's
choice. When the dialog opens, one background job decodes every frame of the movie (about half a
second for a 3-second clip) into a cache folder; after that every frame is shown at once. **Save as Photo** writes the frame as a lossless PNG next to the still
(`IMG_1234-Key-1140ms.png`, never overwriting), carrying the still's capture time, place and camera,
adds it to the library and stacks it on top of the still.

The same works without the window: `live.info`, `live.frame` and `live.saveKeyFrame` (see
`engine.commands`), so scripts and agents can do it.

## How the movie is found

Next to the still, with the same name (`IMG_E1234` stills, the edited ones, use `IMG_1234`'s movie),
in any letter case. The still's Apple maker note (tag `0x0011`) and the movie's QuickTime metadata
(`com.apple.quicktime.content.identifier`) carry the same UUID: when both name one and they differ,
the movie is refused; when both agree, the pairing is `verified`; when one has none, the file name
alone pairs them. The camera's chosen moment is the start of the one sample on the movie's
`com.apple.quicktime.still-image-time` timed-metadata track; the frame chosen is the one on screen
at that moment. Frame times come from the movie's headers, so the slider counts the frames a player
shows (a trailing sample the movie's edit list cuts off is not one).

## Limits

- Frames are taken with **ffmpeg**, which must be installed (`brew install ffmpeg`), or named by
  `LIGHTCRAFT_FFMPEG`. LightCraft has no HEVC video decoder of its own; a pure-Rust one in craft-libs
  would remove this requirement.
- The saved frame has the movie's resolution (about 1.9 MP on an iPhone 12), not the still's.
  Colour is the movie's: SDR (Rec. 709) movies are right; HDR (HLG / Dolby Vision) movies are not tone mapped.
- The movie is found only beside the still. A Copy or Move import copies the still and leaves the movie
  behind, so photos imported that way can no longer find it. The Import dialog counts movies among
  "files skipped (not a supported photo type)".
- Not supported: playing the movie, and Apple Photos' own edits (they live in its library database,
  not in the files).
