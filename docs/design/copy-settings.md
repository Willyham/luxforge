# Copy and paste settings

Status: **implemented and qualified on the owner's M4 Pro / Metal**, with native verification on Apple M2 / Metal too. Quick verification and the background `copy-settings` journey pass with generated JPEGs and a public Nikon Z6 RAW, including both directions of white-balance skips, changed Select targets, undo and unchanged original hashes. The rendered tier passes on the M4 with the owner's RAW manifest. No Windows or Linux qualification is claimed.

Copy settings reads chosen adjustment groups from one photograph into a settings clipboard. Paste settings applies the clipboard to the open photograph, or to the photographs selected in the filmstrip or in Select, as one history entry per photograph. It reuses the [presets](presets.md) machinery: a settings set, `preset.capture` and the composite field-patch action. It is not a second preset system: a clipboard is transient, it names its source photograph rather than a library preset, and it never touches the library.

## Boards

Proposed boards, drawn at 1440 × 900 logical points and rendered at 2×. Each one is also a standalone HTML page under [copy-settings/html](copy-settings/html/index.html). The photographs are the Develop and catalog boards' own; the values, names and times are illustrative. The boards' filmstrip header reads "Development set"; the app shows the Develop folder's path there.

| Board | Shows |
| --- | --- |
| [Copy settings…](copy-settings/copy.webp) | Develop with the chooser open under the title bar's Copy button: one checkbox per adjustment group with its Custom or Original caption, All · Edited · None, the note naming what stays with each photograph, and Copy |
| [Pasted, filmstrip selection](copy-settings/paste.webp) | Develop after a paste: the history entry, the status bar's skipped white balance with Undo, the Paste tooltip, four photographs selected in the filmstrip and the menu a right press on one of them opens |
| [Paste in Select](copy-settings/select-paste.webp) | Select with six photographs selected: the Info panel's clipboard card and **Paste settings to 6**, and the confirmation every paste to more than one photograph asks for |
| [Components and states](copy-settings/components.webp) | The title-bar buttons in each state, chooser rows, status-bar sentences, palette entries, the batch report and filmstrip cells |

![Copy settings chooser](copy-settings/copy.webp)

## What a person does

- **Match a shoot.** Edit one frame, press `⌘C`, step through the others with the arrow keys and press `⌘V` on each. Each paste is one entry in that photograph's history, undone with `⌘Z`.
- **Choose what to carry.** `⇧⌘C` opens the chooser to pick the groups, for example everything but the vignette. That choice is remembered, so the next `⌘C` carries the same groups without asking.
- **Paste to many.** In Develop, `⌘`-click or `⇧`-click photographs in the filmstrip and press `⌘V`. In Select, select photographs in the grid and press `⌘V`, or use **Paste settings to N** in the Info panel. One confirmation covers them all; each photograph gets its own entry.
- **Carry on from the last frame.** `⌥⌘V` pastes the remembered groups from the photograph shown just before this one, without copying first and without changing the clipboard.

## What is copied

Copy carries the **adjustment groups**: the groups of every presettable field-patch action, which is exactly what a preset carries. These are Basic's White balance, Tone and Colour; the Tone curve; Detail's groups; Presence; the colour mixer's Hue, Saturation and Luminance; the vignette; and grain. The groups are derived from the registered modules' control descriptors ([settings groups](#programmability)), so a module added later with presettable patches, such as colour grading, appears in the chooser with no change here. Copy carries values, never a recomputing step: copying Basic's Tone group after [Auto tone](auto-tone.md) carries the values Auto set on the source, not an Auto step re-analysed on each target.

**White balance follows each photograph's kind**, as presets do. The White balance group copied from a RAW photograph is the RAW development's (`set-raw`: As shot, or a temperature and tint in kelvin). Copied from a JPEG, it is Basic's relative temperature and tint. A RAW white balance pasted onto a JPEG is skipped, and so is a JPEG's relative pair pasted onto a RAW photograph's global target. Nothing converts between the two. The paste reports each skip with its reason; it is not a failure. For the chooser's captions, `set-raw`'s `white-balance` parameter declares a default of `as-shot`: a RAW photograph left at As shot captures `{white-balance: as-shot}` and reads **Original**, and one with a custom temperature and tint reads **Custom**.

**From the photo itself.** Crop, Perspective and Masks are three more checkboxes, unchecked until the person checks them, because they are usually per photograph. They are not settings: the paste names the source's history entry and the parts to bring, and each target takes them from that entry, in the same history entry as the settings.

- **Crop** brings the frame and its straightening. A photograph of the same shape gets exactly the same frame. Another shape keeps the angle, the centre, the crop's ratio (turned on its side between a landscape and a portrait) and its share of the photograph, moved inside its edges. A source with no crop puts the target's whole frame back.
- **Perspective** brings its values. A source without it resets the target's.
- **Masks** bring the masks and the adjustments made inside them, as fractions of the frame, under identities of their own. They replace the masks the target had; its global layers stay. A source with no masks leaves the target's alone, and Masks is not offered for it. A mask a model selected (Subject, Object, Sky and the like) belongs to its own photograph's pixels, so it is skipped with a reason, as is a masked layer of a module that does not apply to the target.

**Stays with each photograph** and is not copied: orientation, lens correction and the RAW look ([later](#later)). The chooser says so in one line, with no disabled checkboxes for them. Without Masks, a masked layer on the source is not copied, and one on the target is neither read nor changed.

**A checked group at Original resets that group on the target.** A copied group carries all of its fields. A group at its declared defaults therefore makes the target's group match it, which is what "make this photograph look like that one" needs. A group that is not checked is not in the clipboard, and the target keeps its own values for it.

## The settings clipboard

One clipboard per desktop window, held in the desktop's view state and lost when the window closes. It holds:

- the settings set `preset.capture` returned, which is values, not a reference;
- the chosen groups, as `preset.groups` declares them;
- the source photograph's display name, asset ID and entry ID, and its kind;
- the time of the copy.

The values are read **when Copy runs**. A later edit to the source does not change the clipboard, and neither does editing or deleting a library preset. A newer copy replaces the clipboard. Nothing is written to the system clipboard, and agents do not see the desktop's clipboard ([parity](#programmability)).

**The remembered choice** is the set of groups the last confirmed Copy checked in this window. It starts as every adjustment group except White balance, matching the create-preset form, because white balance is usually per photograph. `⌘C` copies the remembered choice. The chooser opens with it checked. Paste from previous uses it too.

## Copy

**Quick copy (`⌘C`)** copies the remembered choice from the source photograph's displayed entry. The status bar says what happened: "Copied 10 groups from will-sapa-drone.jpg · Paste ⌘V".

**The chooser (`⇧⌘C`, or the title bar's Copy button)** is a popover under the button, sized like the Export menu's family of popovers:

- A header names the source photograph, its entry and its kind.
- A **Check** segmented control offers All, Edited and None, with a count ("10 of 11 groups").
- Rows are grouped under module headings, in registry order, labelled as the create-preset form labels them, both from `preset.groups`. Each row has a checkbox, the group's name and the source's caption for that group: **Custom** in the accent, or **Original**. Edited checks exactly the Custom rows. A module heading checks or clears all its rows and shows a mixed state.
- A group that cannot be captured is listed unchecked with the registry's reason, and Copy leaves it out. This covers a group whose module is unavailable, and an `ambiguous` capture where the source has two global layers.
- **From the photo itself**, below the list and always in sight: Crop, Perspective and Masks, each saying **Edited** where the source has changed it. Masks is disabled and says **None** where the source has none.
- The one-line note about what stays with each photograph, and the line about Original groups resetting.
- Cancel, and Copy (`↩`), which confirms the choice, remembers it and copies.

Escape or a press outside closes it without copying. The captions come from one `preset.groups` read of the source entry, which captures every group and compares each field with its declared default. That is payload work only, with no render. Copy captures again with the checked groups, so an agent's commit while the chooser is open is still read at the moment of the copy.

**Which photograph is the source.** In Develop it is the open photograph's **displayed** entry, so copying during a historical preview copies that earlier entry. A filmstrip cell's menu copies from that cell's photograph at its current entry, open or not. In Select it is the active photograph. Select over files on disk or on a card has no developed photographs, so Copy there is disabled with the reason "Only developed photographs have settings".

## Paste

Paste is disabled while the clipboard is empty ("Nothing copied yet · Copy settings ⇧⌘C"). When the clipboard holds settings, the title bar's Paste button carries the accent dot, and its tooltip names the source, the time and the groups.

### Into the open photograph

With no other photograph selected in the filmstrip, `⌘V` pastes into the open photograph at its current entry. It sends `edit.apply-settings` with a `paste` origin, which follows the ordinary action path: one entry labelled **Paste settings from DSC_4471.NEF**, `asset.state`, one preview job and a history merge. The status bar reads the answer's outcome and skipped settings and names what was pasted and anything skipped, with Undo ("Pasted 1 of 2 groups from DSC_4471.NEF · White balance skipped: RAW does not apply to a JPEG photo · Undo ⌘Z"). A copied group counts as skipped when every field it holds was skipped; a skipped field of a group that otherwise applied is still named ("Some settings skipped: …"). A paste that changes nothing makes no entry and says so ("Nothing changed: IMG_2201.JPG already has these settings", or "… already has the settings that apply" beside what was skipped), and one none of whose groups apply says that ("Nothing pasted: none of the copied groups apply to IMG_2201.JPG").

Paste is disabled, with the same reasons the Presets rows give, while a draft is open, during a historical preview, while a request is in flight and with no photograph. Those reasons about the open photograph stop a paste into that photograph alone; a paste to several selected photographs goes to the batch, which skips any photograph it cannot write and reports it. A paste waiting for its settings request refuses another paste, not an export.

### Paste from previous (`⌥⌘V`)

Paste from previous captures the remembered choice from the photograph this window showed in Develop **just before** the current one, at that photograph's current entry, and pastes it into the open photograph as one entry with the same label. The clipboard is unchanged. It is Develop-only and targets only the open photograph, even when others are selected. With no previous photograph in this window it is disabled ("No previous photograph in this window"). If the previous photograph is no longer in the catalog, it is refused with the core's reason.

### The filmstrip selection

The filmstrip has a selection, with the open photograph always in it:

| Gesture | Effect |
| --- | --- |
| Click | Opens the photograph and selects it alone |
| `⌘`-click | Adds or removes a photograph other than the open one, without opening it |
| `⇧`-click | Selects the range from the open photograph to the clicked one, without opening it |
| `⌘A` (focus not in a text field) | Selects the whole filmstrip |
| Arrow keys, Escape | Arrow keys step to the next or previous photograph and select it alone; Escape selects only the open photograph |
| Right press | Opens the menu (below) |

Selected cells draw a quiet accent border and tint, and the open cell keeps its full accent border. The strip's header says "4 of 9 selected" whenever more than one photograph is selected. The selection is the desktop's view state. It is cleared when the Develop folder changes, and photographs that leave the filmstrip leave the selection.

With more than one photograph selected, `⌘V` pastes to **all** of them. After the [confirmation](#confirmation-and-report), it sends `batch.apply-settings` with their asset IDs. The open photograph is pasted like the others, and the event sync reads it again, as after a batch preset.

**The cell menu.** On a selected cell, the menu offers Paste settings to N photographs… (`⌘V`), Copy settings from that photograph, Copy settings from that photograph…, Select all N (`⌘A`) and Select only the open photograph. On a cell outside the selection, it offers Paste settings to that photograph and the two copies, and leaves the selection unchanged. A paste to one photograph that is not open is a batch of one, with no confirmation.

### Auto Sync

While several photographs are selected in the filmstrip, its header offers **Auto Sync**. While it is on, each settings change the open photograph makes is passed on to the others selected once it is made: letting go of a slider, a reset, a preset, a paste, an undo. Only the fields that changed are sent, so what the others hold in every other field stays, and what the open photograph had before Auto Sync was turned on is not sent.

- The change is `preset.capture {asset_id, entry_id, changed_from}` between the entry last passed on and the current one, sent as `batch.apply-settings` with a `paste` origin naming the open photograph. Each photograph gets its own history entry and is undone there.
- One change is passed on at a time. Entries made while a batch runs are sent together when it ends, so a quick series of edits arrives as one entry on the others.
- The other photographs follow when the slider is let go, not while it moves.
- Geometry, masks and the other parts of the photograph itself are not passed on.
- It ends when one photograph is selected alone, which opening another photograph does.

### In Select

`⌘C` and `⇧⌘C` copy from the active photograph. `⌘V`, the grid's right-press menu (Copy settings, Copy settings…, Paste settings to N) and the Info panel's **Paste settings to N** all paste to the selection. They send `batch.apply-settings {targets: {kind: selection}}` synchronously in the update of the gesture, as Apply preset… does, so it names the selection on screen; a stale view's refusal reads the view again.

The Info panel's Develop band shows a **clipboard card** whenever the clipboard holds settings: "Settings from DSC_4471.NEF", the group count, elapsed copy time and entry, and the group names. The Paste button sits under it, before Apply preset… and Export N…. With an empty clipboard the band shows neither the card nor the Paste button. One batch of this desktop's runs at a time, shared with Apply preset… and Export, and the band and status bar report its progress as theirs do. Over Removed, paste is refused as the other batches are.

### Confirmation and report

Every paste to **more than one** photograph asks first, over the centre: "Paste settings to 6 photographs?". The sheet names the groups and the source, says that each photograph gets its own entry which its own history undoes and that there is no undo for the whole paste, and names what will be skipped. That last sentence comes from the clipboard's kind and the selected rows' kinds; when those rows are not yet held, it states the kind rule and leaves the exact list to the report ("The RAW white balance applies to the 4 RAW photographs; the 2 JPEGs keep their own"). Enter or **Paste to 6** sends it; Cancel, Escape or a press beside it sends nothing. If the selection changed meanwhile, the sheet asks again.

While the batch runs, the status bar and the Performance section show it with Cancel ("Pasting to 6 photographs · 3 of 6"). When it ends, the status bar says what it did ("Pasted to 5 photographs · 1 left out · 2 without white balance") with **Report**. The report lists every photograph left out by file name, with the owner's code and reason, and every photograph done without some settings, with why, plus Copy as JSON. It is the batch preset report's layout. A cancelled or failed batch says so and keeps no report.

## Keys, menus and palette

Text fields keep their own `⌘C`, `⌘V` and `⌘A`. These bindings apply only when focus is not in one.

| Key | Develop | Select (photograph views) |
| --- | --- | --- |
| `⌘C` | Copy the remembered groups from the displayed entry | From the active photograph |
| `⇧⌘C` | Copy settings… (the chooser) | Same, for the active photograph |
| `⌘V` | Paste into the open photograph, or to the filmstrip selection when it holds more than one | Paste to the selection |
| `⌥⌘V` | Paste from previous into the open photograph | Not bound |
| `⌘A` | Select the whole filmstrip | Unchanged (select all) |

The title bar has **Copy** and **Paste** icon buttons before Undo, in both workspaces. Copy opens the chooser, because a press is the deliberate gesture that should show what is copied. The command palette lists Copy settings, Copy settings…, Paste settings (with the target count when more than one photograph is selected) and Paste settings from previous photograph, each disabled with its reason when it cannot run.

## Programmability

Every gesture that reads or writes a recipe is a command service call, and the groups, defaults, captions and predicted skips the chooser draws are the core's own answer:

| Gesture | Request |
| --- | --- |
| Open the chooser | `preset.groups {asset_id, entry_id}` (read-only): the groups, their captions and refusals |
| Copy, quick or chosen | `preset.capture {asset_id, entry_id, groups}` (read-only), naming the checked groups' identities |
| Paste into the open photograph, Paste from previous | `edit.apply-settings {asset_id, settings, origin: {kind: paste, source, source_asset, source_entry?, include?}, mutation}`, after a capture of the previous photograph for Paste from previous |
| Paste to photographs (filmstrip, cell menu, Select) | `batch.apply-settings {targets, settings, origin: {kind: paste, source, source_asset, source_entry?, include?}, mutation}`, then `job.read` and `job.cancel` |

A paste is the presets module's one action, [`apply-settings`](presets.md#the-presets-module), with a `paste` origin: `source` is the source photograph's file name, 1 to 255 characters so any name a platform allows fits (the desktop shows a control character in one as U+FFFD), and `source_asset` its identity, provenance the host does not look up. It parses and plans exactly as a preset does: one `Compose` step per settings key, the same skips and refusals, and one entry. Its label is `Paste settings from <source>`, a source over 64 characters shortened in the middle. The entry stores the settings and the origin, so the history and Copy as JSON request describe exactly what was pasted, and the origin's kind tells a paste from a preset.

**`batch.apply-settings`** takes `targets`, `mutation` and either inline `settings` with their `origin` or a library `preset_id`. It checks the set once exactly as `edit.apply-settings` would, then runs one `batch-settings` job on the library lane, one photograph at a time, each through `edit.apply-settings`'s own path. Request IDs are `<request_id>/<asset_id>`. A photograph is left out as `removed`, `locked` (a running task such as a generative fill holds it), `draft-open`, `history-selected`, `not-applicable` (none of the set's settings apply to it), `unchanged` (it already has them) or with the code and message `edit.apply-settings` refuses it with. The report is `BatchReport {done, skipped, settings_skipped}`, whether the set is a paste or a preset.

**The groups are the core's.** Which adjustment groups exist, their identities, their titles, the White balance default and Custom or Original are `preset.groups`' answer, derived from the registered modules' control descriptors by the one function the desktop's create form calls over its module listing (`luxforge_core::settings_groups`). A group's `id` is its module's and its label (`luxforge.basic/white-balance`); `default_checked` is false exactly for a group its module declares `per_photo`, which Basic's White balance does. With `asset_id`, each group's `state` is `custom`, `original` or `refused` with capture's own `reason`, captured from that entry exactly as `preset.capture` would capture the group's fields. Each group's `kinds` says what capture reads for it on a photo of each source kind and what applying a set captured there skips on another kind, by the apply rule itself (a module that does not apply to the target, a field a control variant supersedes there), so the confirmation's skip sentence and an agent's prediction come from the same declaration.

An agent copies and pastes with the same calls. The desktop's clipboard and filmstrip selection are view state, like a collapsed group or a selected tab: they change no recipe or catalog data, and every paste they lead to names its settings and its targets explicitly. A session clipboard on the owner is [later](#later).

## Engineering constraints

- **Owner and UI threads.** Captures, pastes and batch submissions run as owner tasks off the update loop, except the Select paste naming `{kind: selection}`, which is synchronous in the gesture's update as every selection-target library request is ([performance rule 12](../engineering/performance-rules.md#rules)). Nothing is computed in `view()`.
- **No extra renders.** Capture reads payloads only. A paste into the open photograph costs the ordinary commit and one preview job. A batch costs one `edit.apply-settings` per photograph.
- **Bounds.** A clipboard is one settings set within the 16-action and 64-field bounds, about a kilobyte. The filmstrip selection is at most the filmstrip's size, the Develop folder's at most 100,000 photographs. A batch is bounded by `MAX_LIBRARY_BATCH`.
- **Source preservation.** A paste writes only recipe history entries. Originals are untouched, and an unavailable module refuses the paste explicitly rather than silently dropping its effect.

## Acceptance

- **Core.** `edit.apply-settings` with a `paste` origin writes one entry equal to a preset's stack for the same settings, with the label `Paste settings from <source>`. The tests cover:
  - a no-op that makes no entry;
  - partial groups keeping the target's untouched fields, and a checked Original group resetting;
  - RAW-to-JPEG and JPEG-to-RAW white balance skipped with reasons;
  - masked layers neither read nor written;
  - an unavailable module refused;
  - undo and restore.

  `batch.apply-settings` yields per-photograph entries and the batch preset report's shape over mixed kinds, a removed photograph, an open draft and a historical selection, with cancellation between photographs. `preset.groups` keeps its identities and registry order, leaves only the per-photo White balance unchecked, reads Custom, Original and Refused (an ambiguous stack, an unavailable module) from the named entry, and declares each kind's capture and skips; `preset.capture {groups}` equals capture by the fields those groups name. JSON CLI parity: groups, capture by groups, paste, batch paste and undo through `luxforge-json` equal the same edits made with `edit.set-*`.
- **Desktop.** Unit and real-owner tests cover:
  - the remembered choice and its default;
  - chooser captions against capture, Edited, mixed module headings, unavailable and ambiguous rows;
  - copying from a historical preview;
  - each disabled reason;
  - the filmstrip selection rules in the table above, including Develop folder changes;
  - `⌘V` choosing the open photograph or the selection;
  - Paste from previous with and without a previous photograph;
  - text-field focus keeping the system keys;
  - each request being exactly what an independent JSON client sends.
- **Rendered.** A `copy-settings` smoke scenario runs in the background bundle over supplied JPEG and RAW fixtures:
  - copies with `⌘C` and through the chooser, and pastes into the next photograph in the filmstrip;
  - undoes, pastes from previous, and pastes to a three-photograph filmstrip selection through its confirmation;
  - pastes to a Select selection with a RAW-to-JPEG white balance skip, then opens and reads the report.

  Every frame correlates the clipboard, the selection, the revision and entry, the history label, the stored layer payloads and the status sentence, and the target photographs' pixels move in the source's direction.
- **Documentation.** Feature status, the user guide, the Develop workspace's tool array and keyboard table, the catalog design's Info panel, the presets design's Later table and the roadmap describe delivered behaviour only.

## Decisions

1. Copy carries the presettable adjustment groups and, when checked, the source's crop, perspective and masks. Orientation, lens correction and the RAW look are later.
2. Every group except White balance is checked by default, and neutral groups are included so the target matches the source. The last confirmed choice is remembered for the window, and `⌘C` copies it without asking.
3. Develop's filmstrip has multi-selection, and `⌘V` pastes to it.
4. Paste from previous (`⌥⌘V`) is included.

Recorded defaults, which the implementer may refine within this contract: the title-bar placement of Copy and Paste; Copy's button opening the chooser; one in-memory clipboard per window, not written to the system clipboard; the `Paste settings from <source>` label; a confirmation for every paste to more than one photograph; the clipboard card in Select's Info panel; the filmstrip selection gestures; Paste from previous targeting only the open photograph; and the sizes, wording and layout of the boards.

## Later

| Item | Needs |
| --- | --- |
| Orientation and lens correction | A transfer rule for photographs of other cameras and lenses: a lens profile only where it matches |
| Model-selected masks | Running the selection again on each target, as Lightroom does for Subject and Sky |
| Auto Sync while a slider moves | A multi-photograph draft; today the others follow when the slider is let go |
| System clipboard document | A `luxforge.settings` text format and a bounded clipboard read, so a copy pastes across windows and into agents |
| Save the clipboard as a preset | A `preset.create` from the clipboard's settings and a name |
| A session clipboard on the owner | A `session.state` slot, if agents need to paste what a person copied |

## Performance review

Copy reads stored entry payloads through `asset.state` and `preset.capture` on an owner task. It neither opens originals nor renders. Paste uses the composite planner and cached verified source preparation; a changed entry follows the ordinary preview path. No full-frame allocations or image cache are added. The clipboard is bounded by the settings schema (16 actions, 64 fields per action), shared through an `Arc`; each window holds one capture and one chooser.

The owner validates bounded settings and resolves batch targets, then the library lane advances one photograph at a time. Validation and no-op checks compare payloads. Single paste reads back its changed entry; batch completion resynchronizes the open photograph and catalog counts. Copy and selection alone schedule no preview or upload. Batch monitoring reuses the authoritative job subscription; there is no polling timer. Chooser captions are captured once per open, then values are captured again at confirmation. Filmstrip derivation draws only visible cells and stepping allocates no selection. Paste adds no render algorithm, so the exact-buffer tests compare paste with direct actions and the native scenario checks the ordinary rendered output. No 24 MP timing run or performance improvement is claimed: the feature requires functional and rendered verification and adds no render path.
