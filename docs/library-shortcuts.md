# Library ratings, labels and flags

To group photos marked with `P`, choose **View ▸ Sort ▸ Flag** or **Flag** in the bottom Sort menu.
Descending puts picks first, followed by unflagged photos and rejects. Ascending reverses the order.
The current selection stays in place. The command is `library.sort` with `{"key":"flag","ascending":false}`.

Select photos in Photo Grid or Square Grid, then use:

| Key | Action |
|---|---|
| `Enter` | Open the active photo in Detail from Photo Grid or Square Grid |
| `Cmd+Shift+D` (macOS) / `Ctrl+Shift+D` (Windows/Linux) | Select only the active photo |
| ⌘⇧K / Ctrl+Shift+K | Edit Keywords: show the Keywords panel and open the keyword picked in its Keyword List in Edit Keyword Tag |
| `0` | Clear the star rating |
| `1`–`5` | Set the star rating |
| `[` / `]` | Decrease / increase each selected photo's rating by one, within 0–5 |
| `6`, `7`, `8`, `9` | Set a red, yellow, green or blue label |
| `P` | Flag as a pick |
| `X` | Flag as rejected |
| `U` | Clear the flag |
| `` ` `` (backtick) | Cycle the flag: unflagged → pick → reject → unflagged |
| `Cmd`/`Ctrl` + `↑` / `↓` | Raise / lower flag status (reject < unflagged < pick; stops at either end) |
| `Shift` + `0`–`9`, `P`, `X` or `U` | Apply the action and select the next photo |
| ⌘⌥⇧K / Ctrl+Alt+Shift+K | Set Keyword Shortcut: type the keywords, with commas between them, that `Shift+K` adds |
| `Shift+K` | Add the keyword shortcut's keywords to the selected photos, or remove them when every selected photo has them all |
| `\` (backslash) | Show / hide the Filter Bar |
| ⌘K / Ctrl+K | Add Keywords: show the Keywords panel with the cursor in its Add keyword box |
| ⌘L / Ctrl+L | Enable Filters: switch the filter off and on |
| ⌘⌥K / Ctrl+Alt+K | Enable Painting: paint the painter box's keyword, or stop painting |
| ⌘⌥⇧C / Ctrl+Alt+Shift+C | Copy Metadata: copy the active photo's metadata |
| ⌘⌥⇧V / Ctrl+Alt+Shift+V | Paste Metadata: paste the copied metadata on the selected photos |

Enter opens the active photo without changing the selection. Text fields, dialogs and open popups keep the key; a custom Enter binding takes precedence. Enter has no additional action in Detail.

Select Only Active Photo (Edit menu) narrows the selection to the active photo. It does not change
the photo, its edits or the last edit Undo step, and it works in any view that has an active photo.
It can be reassigned or disabled in Help → Keyboard Shortcuts; text fields and dialogs keep the key.

The rating keys `0`–`5` and the colour-label keys `6`–`9` are the default keys of commands of their own
(Clear rating, Rate ★ to Rate ★★★★★, and the Red, Yellow, Green and Blue labels). Help → Keyboard Shortcuts
lists each as a row, so any of them can have another key, and Photo → Set Rating and Set Color Label show
the key each row has. A moved rating or label answers to its new key alone and its digit stops; a digit
given to another command is taken from its rating or label, and ↺ gives it back (taking it from that
command). The key does what the digit did: it acts on all selected photos in the grids and on the active
photo in Compare and Survey, and Auto Advance follows. `Shift` with a digit is not a row: `Shift+0`–`Shift+5`
and `Shift+6`–`Shift+9` stay fixed keys that apply the action and select the next photo, whatever key the
plain action has (Help → Keyboard Shortcuts lists them under Fixed keys, as "Rate ★★ and advance" or "Red
label and advance"), and like every fixed key they give way to a key you gave to a command. Keymaps saved
before these rows existed keep working unchanged.

Purple and clearing a colour label are available in Photo → Set Color Label and the photo context
menu. Purple has no default number key, matching Lightroom Classic. Clear Color Label has none either,
but it is a command of its own: give it a key in Help → Keyboard Shortcuts and the key clears the label of
the selected photos, as the Photo → Set Color Label → None row does (which then shows the key). Rejection marks a photo for
culling; it does not delete the original or remove it from the library.
Every rating, flag and colour-label change confirms itself with one brief bottom toast, whichever key, menu
row or button made it: the Shift variants (`Shift+X`, `Shift+Z`, `Shift+U`, `Shift+P`, `Shift+0`–`9`), `[` / `]`,
the backtick and `Cmd`/`Ctrl` + `↑` / `↓` say the same as the plain keys ("Rated ★★★", "Rating cleared",
"Flagged as Pick", "Flagged as Reject", "Unflagged", or the colour or your custom label name, and "Color label
cleared"). The toast names the photo that changed, not the one Shift or Auto Advance moves on to, and in Compare and
Survey (which act on the active photo only) it names that one. When the change reaches several photos it adds how
many: "Rated ★★★ · 12 photos". The count is the photos the key acted on, including any that already had the value.
A `[` / `]` or backtick step on a mixed selection that leaves the photos different says "Rating changed · 12 photos"
or "Flag changed · 12 photos". A key that is refused (no photo to act on) shows no toast and changes nothing
(showing the reason on screen is left to #777).
Labelled thumbnails have a translucent matching colour on the square-grid surround, photo-grid
footer (translucent, over the bottom of the photo) and Detail filmstrip surround. The white active-photo outline remains clear.
The label confirmation uses a pale matching background with dark text; ratings and errors retain
their neutral HUD styling. Custom names use the underlying label's colour.

Bracket ratings use each photo's own starting rating, and the changed photos form one Undo / Redo
step. AutoWrite uses the normal rating metadata path. In Detail, including Masking and Remove,
`[` / `]` keep resizing the brush and shifted brackets keep adjusting feather. Saved overrides,
remapping and disabling the default brush bindings take precedence over their grid bracket actions.
The separate Decrease Rating / Increase Rating commands can also be assigned in Help → Keyboard Shortcuts.

`\` shows and hides the Filter Bar in Photo Grid and Square Grid, as in Lightroom Classic's Library; in
Detail and in the full-screen preview (`F`) it keeps showing the original (Develop's Before / After key).
View → Filter Bar (`Shift+F`) works in every view. A Show Original moved to another key keeps its meaning
in the grids, and `\` given to another command runs that command.

## Map view

| Key | Action |
|---|---|
| ⌘⌥3 / Ctrl+Alt+3 | Open the Map view (View → Map) |
| `\` (backslash) | In the Map view: show / hide the map's location filter bar |
| ⌘K / Ctrl+K | In the Map view: lock / unlock the markers (elsewhere it stays Add Keywords) |
| `H` | In the Map view: hide / show the photo pins (elsewhere it stays Remove) |
| `O` | In the Map view: show / hide the saved locations list (elsewhere it stays the mask overlay) |
| `=` / `-` | In the Map view: zoom the map in / out (elsewhere the grid's thumbnail size) |
| ⌘= / ⌘- / ⌘0 (Ctrl) | In the Map view: zoom the map in / out, fit it to the photos (elsewhere the photo's zoom) |
| ⌘1 … ⌘6 (Ctrl) | In the Map view: the Map Style list's styles (elsewhere the edit sections) |
| ⌘⇧K (Ctrl+Shift+K) | In the Map view: show / hide the map legend (elsewhere Edit Keywords) |

In the Map view these keys follow the same rule as `\` in the grids: they act on the map only while their default
commands (Show Original, Add Keywords, Remove, Mask Overlay, the thumbnail size and zoom, the edit sections, Edit Keywords) keep those keys, and a key
given to another command runs that command. Window ▸ Map lists them.

Flag cycling and raise/lower use each photo's own flag, so a mixed selection steps together without being made uniform. Adobe's shortcut list names the backtick "Cycle flag settings" but does not state the order; unflagged → pick → reject is LightCraft's choice. The key is the logical grave key, so it follows the keyboard layout (on layouts where it is a dead accent key, assign another key in Help → Keyboard Shortcuts to `photo.cycleFlag`).

`Home` and `End` make the first or last photo of the view the active, selected one. `Shift` + `←` /
`→` add the previous or next photo of the view to the selection and make the added photo active; the
key never removes a photo from the selection, and at either end of the view it does nothing. These
four keys work in Photo Grid and Square Grid only. In both grids, `Page Up` and `Page Down` scroll one page while keeping the active photo and selection. They wait in Detail, Compare and Survey, in the
full-screen preview (which covers the grid), while a text field or a dialog has the keyboard, and
when you gave the same key to a command in Help → Keyboard Shortcuts, where they are listed under
Fixed keys.

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:dc9854f2da3019574717caf12bc49376f2dbb2ade796b6d48cba6adf6f86acb5 -->

In the Library sidebar (**Folders**, **Local**, **Albums**, **Keywords**, and **By Date**), `⌘→` (`Ctrl+Right` on Windows and Linux) expands the focused branch and all of its nested subfolders (`folder.expandAll`), and `⌘←` (`Ctrl+Left` on Windows and Linux) collapses the focused branch and all of its nested subfolders (`folder.collapseAll`). Unmodified `→` and `←` continue to expand or collapse one level at a time. Both commands are listed and rebindable in **Help → Keyboard Shortcuts** and yield to text fields, dialogs, popups, sliders, and full-screen mode.

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:1da9364fb042c2ac69da2d64d35f29de67bda1e1d93faaed1cf0d4c643758611 -->

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:2fde98d59c7b33c350739441f17fe98e447f8853d055f6c5e8f5c414571a2501 -->

Local shows folders up to eight levels below each place. An expansion opens every folder below the expanded one, down to that depth: a few background workers list the branch level by level, and the rows appear as the listings come in. Collapsing the branch, hiding its place or quitting stops that work; folding or hiding the Local section, hiding the Library panel or going full screen holds it until Local is shown again, when it goes on by itself; and collapsing a folder inside it stops the work in that folder until it is opened again; a folder that does not answer (a sleeping network drive) holds up only its own worker. Once listed, a folder is read again only while its row, or a row inside it, is on screen, so a folder added outside LightCraft below a row that is off screen appears when that row comes into view; renames, moves, new folders and imports made in LightCraft show as before. An expansion reply acknowledges the request; `descendantLimit` is `null`, as no expansion stops at a number of folders. A named expansion returns `deferred: true` if an ancestor is closed, the Library panel is not visible, or the Local section is hidden or collapsed. The saved expansion takes effect once the branch is visible. While the Local section is open, `ui.inspect` reports `localExpansion.pending` (true until the expansion's listings have settled) and `localExpansion.errors` for the current tree, including failed ancestor listings that hide an active expansion. Readable folders remain visible if a listing fails in part; a toast reports those failures even while other listings remain pending.

<!-- /coderabbit-ai-generated:v1 -->

<!-- /coderabbit-ai-generated:v1 -->

<!-- /coderabbit-ai-generated:v1 -->

Grid actions apply to all selected photos and support Undo / Redo. In Compare and Survey, culling
actions apply to the active photo; the rating, flag and colour label rows of a selected photo's
right-click menu there (or its filmstrip thumbnail's) make that photo the active one and act on it
alone; opening and closing the menu changes nothing. Auto Advance moves forward
after an action, from the keys and from those menu rows alike; holding Shift with
Auto Advance on still advances only once. The last photo stays selected. Text fields keep their
keyboard input. With the Crop panel open (in Detail) `P` and `U` still pick and unflag, and Auto Advance
moves on after them; there `X` swaps the crop aspect instead of rejecting.
Shifted number keys also use the physical number key when the keyboard reports punctuation
(for example, `Shift+1` as `!`). Letter shortcuts continue to follow the keyboard layout.

The plain digit keys follow the physical key too on layouts that type punctuation on the digit row (French
AZERTY types `&é"'(-è_çà`), within limits: a key counts as its digit when egui names the typed character as
punctuation, no ⌘, ⌥ or ⌃ is held, the rating or label is still on its digit and no command has the typed
key. French `'` (the 4 key) rates ★★★★, and the `!` of macOS's French layout (the 8 key) sets the green
label, without Shift and without advancing, as the digits do on a US keyboard. `-` (the 6 key on a French PC
keyboard) and `+` (the 1 key on Czech and Slovak keyboards) stay Decrease / Increase Grid Thumbnail Size, so
those layouts give Red label or Rate ★ another key in Help → Keyboard Shortcuts. The keypad's arrow keys with
Num Lock off are never digits.

`Shift+P` picks and advances in the two library grids. In other views it retains LightCraft's
Presets-panel binding. `Shift+Z` remains an alternative pick-and-advance key in all views.

The macOS native menu displays plain-key bindings but leaves execution to egui; only shortcuts
AppKit delivers to the menu (Command, Control or function keys) are skipped by egui; a rating or label given
such a key runs from its Set Rating or Set Color Label menu row, which applies Auto Advance and the Compare
rule as the digit does. The native
menu correction is adapted from [PR #261](https://github.com/storytold/lightcraft/pull/261),
commit `4e012a59a6d2442ba749f109ea27aadb5c0b11a5` by Gardy, and addresses the cause reported in
[issue #283](https://github.com/storytold/lightcraft/issues/283). That PR was open when checked
on 2026-10-08; this work extends its fix with library culling bindings and tests.

## Grid thumbnail size

`=` makes the grid thumbnails larger and `-` smaller (`+` also enlarges), as in Lightroom Classic. Each
press moves the bottom-bar slider by 30 pt within its 90–480 pt range and stops at either end. The keys
work in Photo Grid, Square Grid and People (the views with the slider), do nothing in Detail, Compare,
Survey and Reference, and leave text fields alone, so the search box still types `-` and `=`. `⌘=` /
`⌘−` remain Zoom In / Out. The same steps are the View ▸ Increase / Decrease Grid Thumbnail Size
commands (`view.thumbSizeUp`, `view.thumbSizeDown`, reachable from the control channel and MCP, which
return `{"size"}`); the size is saved with the other interface settings.

## Keyword painter

`⌘⌥K` (`Ctrl+Alt+K` on Windows and Linux) is Photo ▸ Enable Painting (`tool.enablePainting`). It
paints the keyword typed in the Keywords panel's painter box: LightCraft shows the grid, and a click on a
photo there adds the keyword or takes it off. Pressed again while painting, the key stops painting, as `Esc` does.
With the box empty, the key opens the Keywords panel and asks for a keyword to paint. The shortcut list
names the key only; stopping on a second press and opening the panel are LightCraft's choice. The key
can be reassigned in Help → Keyboard Shortcuts.

## Keyword sets

`⌥1`–`⌥9` (`Alt+1`–`Alt+9` on Windows and Linux) add or remove the current keyword set's keywords on
the selected photos. `⌥0` makes the next keyword set current and `⌥⇧0` the previous one (`Alt+0` /
`Alt+Shift+0`), in the order of the Keywords panel's Keyword Set menu: Recent Keywords, then the saved
sets. After the last set comes Recent Keywords again, and before Recent Keywords comes the last set;
with no saved sets the keys leave Recent Keywords current. The shortcut list does not say what happens
past either end; wrapping around is LightCraft's choice. The same steps are the Next / Previous
Keyword Set commands (`keyword.nextSet`, `keyword.previousSet`), which return what `keyword.sets`
returns, and both keys can be reassigned in Help → Keyboard Shortcuts.

Public behavior references, checked 2026-10-08 (thumbnail size: 2026-10-13; keyword painter and keyword sets: 2026-10-24):

- [Lightroom Classic keyboard shortcuts](https://helpx.adobe.com/lightroom-classic/help/keyboard-shortcuts.html)
- [Lightroom Classic flagging, labelling and rating](https://helpx.adobe.com/lightroom-classic/help/flag-label-rate-photos.html)

Only public descriptions were consulted. No Adobe assets or application data are included.
