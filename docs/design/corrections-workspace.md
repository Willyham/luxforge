# Corrections in the Develop workspace

Status: **decided, with the defaults under [decisions](#decisions); implemented in the desktop; qualified on the M4 against the corpus and on JPEG and RAW; the owner has accepted Heal after a blinded review. The interaction timing has not been run; it is not a pass.** This is the design of the Corrections mode, its canvas gestures, its panel and its keys. What a correction *is* stays the [Corrections design](corrections.md)'s: the repair stage before Detail, ordered Clone/Heal operations that each sample only the operations before them, content-space paths in the shared stroke store, the `draft.*` lifecycle and `preset: false`. This design owns what the person sees and does, including automatic sources, moving a correction's destination and the operation limit.

Where something isn't specified here, the reference is Lightroom Classic's Healing tool, for familiarity rather than as a checklist. The modifier keys follow Photoshop and Lightroom wherever the two agree.

## Boards

Boards, drawn at 1440 × 900 logical points and rendered at 2×. Each one is also a standalone HTML page under [corrections/html](corrections/html/index.html). The photograph is the owner's Sapa drone JPEG at 27%. The repairs drawn on it are real offsets of its own pixels, so they blend as Clone would. Names, values and history are illustrative.

| Board | Shows |
| --- | --- |
| [Placing](corrections/place.webp) | Corrections mode with four corrections and nothing selected: a pin on each, the brush with its `+` over an unrepaired blotch, the band's settings and the stack. The board titles the settings New correction, where the band says **Next spot** |
| [Selected and stacked](corrections/selected.webp) | Heal 5, a stroke painted over Heal 2, selected: its outline, dashed source, arrow and source pin; Heal 2's pin still visible inside it; the selected correction's settings, **New source** and **Delete**, which the board draws in its row and the band draws in the one group above the list |
| [Painting from a set source](corrections/source.webp) | A Clone stroke in progress after `⌥`-click: the live repair, the faint painted footprint, the source crosshair moving with the brush at the set offset, the draft bar, a drafting row at the top of the stack and Source **Set** in the accent |
| [Components and states](corrections/components.webp) | Cursors for each gesture, pins and handles in each state, stack rows, the row menu, the key map, notices and status-bar sentences |

![Corrections mode with Heal 5 selected over Heal 2](corrections/selected.webp)

## Principles

- **A press on the photograph adds a correction.** Only a pin or the selected correction's handles can catch a press. Every other press adds a new correction, including one that lands inside an earlier repair. The brush cursor carries a `+` to say so, the band's settings are headed **Next spot**, and the status bar names the kind that will be added.
- **One set of sliders, whose heading says what they set.** With nothing selected it is **Next spot** and the sliders describe the next press; with a correction selected it is that correction's name and they change it. The list holds only rows. Selecting a correction carries its settings over to the next spot, so deselecting moves no slider.
- **People never see an ID.** A correction is named by its kind and a number the photograph never reuses (`Heal 5`). It is chosen by its pin or its row, never by typing a number. The API still uses the stable operation ID.
- **The source is automatic unless the person sets it.** A click or stroke with no source set takes the best match from the surroundings. The chosen source is shown at once and can be dragged or replaced with `/`.
- **Corrections stack.** Each one samples the photograph as the corrections below it left it. Painting over a correction repairs the repair, and the stack's order is visible and can be changed.
- **Every gesture is one entry.** Placing, moving, resampling, resizing, changing kind or settings, reordering and deleting each commit one undoable entry with its own label. Pointer motion writes nothing.

## Entering and leaving

Corrections is a mode-strip entry after Mask, with the healing icon and the tooltip "Corrections (Q)". The module's canvas declaration names icon `heal` and shortcut `q`; `Q` is Lightroom's letter, and [AI editing](ai-editing.md#the-flow) places Remove under it. It can also be entered from the palette.

The mode is a tab of its own, as Mask mode is. While it is active, the tools panel shows the **Corrections band** under the histogram, where the Masks band sits in Mask mode, and the band replaces the module sections: no adjustment applies through a correction, so nothing is drawn under it. Leaving the mode hides the band and brings the sections back. Outside the mode Corrections has no section in the tools panel; the status bar's stale-patch count, the API and the corrections' pixels do not need one. Pins and outlines are drawn only in the mode, and the corrections render everywhere.

The mode is left with `Q`, another mode, or Escape once Escape has nothing else to undo (see [keys](#keys)). Leaving the mode with a stroke held cancels the stroke first.

## The canvas

### Adding

The brush is always in hand. The cursor is the brush's outer circle with a dashed inner circle at the feather's start and a `+` at its centre. It is drawn only over the canvas with nothing open over it: over the palette, the Settings sheet or a menu, and anywhere while one of them is open, the pointer is the system's arrow and no brush is drawn, as for the mask brush.

- **Click** (the pointer moves less than 3 pt before release): adds a **spot**, a one-point path at the current size.
- **Drag**: paints a **stroke**. Capture uses the shared path grid. Release commits one entry, and Escape while the button is down discards the stroke.
- **`⇧`-click**: adds a straight stroke from the end of the last stroke this window placed in this mode to the click. With no such stroke, it adds a spot.
- **`⌘`-drag** (Ctrl elsewhere): Lightroom's gesture. The press places a spot, and the drag pulls its source out to the release point, with the source outline following live. It commits one entry with a set source.

With an automatic source, the painted footprint is tinted faintly while the button is down, because no source exists yet. On release, the command service picks the source (see [automatic sources](#automatic-sources)) and commits. With a set source, the stroke renders as a live repair through the draft, under the same tint.

A new correction is selected when it commits, so its source is visible immediately, as a committed gradient is in Mask mode. The status bar says where the source came from: `Added Heal 7 · source picked 96 px left · press / to try the next`.

### Setting a source

- **`⌥`-click** (Alt elsewhere) sets the source for new corrections, as in Photoshop. While `⌥` is held, the cursor becomes the source crosshair at brush size, and pins ignore the press. The next press stores the offset from the source to its own position. Following presses keep that offset, which is what cloning a pattern across several strokes needs. While painting, an accent crosshair at the offset follows the brush and shows exactly what is sampled.
- **A source stays on the photograph.** Every source's whole footprint lies inside the content frame, a stage pixel in from each edge (the footprint's part inside the frame, where it is wider than the frame). A kept offset carried to a press by an edge or a corner turns to the other side on each axis where it would leave, keeping its distance from the destination, and moves inward where the other side does not hold it either; the crosshair and the live source show where it lands. A source placed at a position (the first press after an `⌥`-click, a `⌘`-drag) moves inward just far enough. The core owns the rule (`luxforge_core::fit_correction_source`, `SourceFit::Turn` and `Clamp`) and stores a sent source by it, so the overlay draws the source where it commits. The frame is the content stage the repair reads, before crop and geometry, so a source can lie in a part a crop hides or, at a percentage zoom, outside the view.
- The band's **Source** control shows **Auto** or **Set** with the offset (`150 px above`). Choosing **Auto**, or pressing Escape with nothing selected and no press held, clears it.
- Shift is not a source key. Both reference applications use it for straight lines, and it does the same here.

### Pins, selection and handles

Every correction has a **pin**: a 12 pt white ring on a translucent dark fill. A spot's pin is at its centre and a stroke's is at its first point, as in Lightroom, so a stroke painted across another correction does not hide that correction's pin. Hovering a pin draws the correction's outline, its dashed source outline and an arrow from the source to the destination, and shows a tooltip. A press on a pin selects its correction, and the pin turns accent.

The **selected** correction shows:

- **Its outline** (white), the edge of the area its coverage covers: the union of the brush's capsules along the stored path, traced over the distance to the path, so a stroke brushed back over itself has the outline of one pass and a hole it encloses is outlined too. The faint footprint of an automatic add fills the same area once.
- **Its source** (dashed white) with a smaller hollow source pin, and the arrow from source to destination.
- **A size handle** (white square) on the right of a spot's outline. A stroke is resized with the Size slider.

Drags, each one draft and one entry on release (`Move Heal 5`, `Move Heal 5 source`, `Resize Heal 2`), and a release that moved nothing writes nothing:

- **Pin**: moves the destination by translating its whole path. The source stays where it is and the offset changes, as in Lightroom. This keeps a carefully chosen source in place while the repair is nudged.
- **Source pin or dashed outline**: moves the source, which stops with its whole footprint inside the frame. The correction's source becomes a set source.
- **Size handle**: changes a spot's radius about its centre; a source the larger footprint would push past the frame moves inward, as it does for the Size slider.

Hit order is the selected correction's handles, then pins from the top of the stack down. A press anywhere else adds. Pins within 9 pt of the pointer catch it, and when two overlap the topmost wins; `↑`/`↓` reach the other. `⌥` and `⌘` presses bypass pins. With pins hidden (`H`), there are no hit targets and every press adds.

Handles and outlines map through the core's geometry contract (`render.locate`/`render.transform`), including nonlinear Lens and Perspective warps, crop, straighten, quarter turns and mirroring, using the shared warped-path drawing. As with resting mask handles, the previous map keeps drawing until a new entry's map arrives, and a press waits for the fresh map.

### Drafts and notices

The **draft bar** appears only while a draft is open, and it names the correction in the accent and what the gesture is doing: `Clone 6 · painting · from the set source 150 px above · release commits one entry · Cancel esc`. Between gestures there is no bar, and the status bar carries the hint: `Corrections · Heal · click for a spot or paint a stroke · source picked automatically · ⌥-click sets one`.

If no automatic source qualifies, the stroke stays drafted and tinted under the notice **No automatic source fits · ⌥-click one to finish · Cancel**. An `⌥`-click commits the stroke with that source. A painted stroke is never thrown away by a failed search. At the operation limit, a press is refused before any draft starts, with `100 corrections is this photograph's limit` and the core's `resource-limit` reason. The cursor shows the refusal state over the photograph.

## The Corrections band

From top to bottom, at the module-panel density:

1. **Band header**: Corrections, a dot when any correction exists, `Esc to close` (`Esc to deselect` while one is selected) and a reset (`edit.reset-corrections`, one entry, `Reset corrections`, undoable like every module reset).
2. **Next spot**, or the selected correction's name (`Heal 5`): the kind as a full-width segmented control (**Heal** | **Clone**), then **Size**, **Feather** and **Opacity** sliders, then **Source**: `Automatic`, with the note `⌥-click the photo to choose where from`, or the chosen offset in the accent with **Use automatic** beside it and the note `Used for each new one until you press Esc`. For the next spot these are view state and commit nothing. For a selected correction each change commits one entry on release or Return (`Heal 5 · Opacity 80`), and in place of the set source the group shows its **Source** readout (`Auto · 175 px below`), **New source** and **Delete**. The kind control changes a selected correction's kind (`Change Heal 5 to Clone`), while Remove and Object deselect it. `[` and `]` always set the next spot, so they deselect first. They persist in the window across photographs. In a run that serves a fill module, **Remove** is the kind control's third segment; under it the band shows only Size and the Remove group ([AI editing](ai-editing.md#the-delivered-workflow)), and a press paints a fill selection rather than adding a correction. While the `ai.analysis` experiment is on, **Object** is the fourth: no brush is in hand, the cursor is a crosshair over the hovered object's outline, a click selects the object, a loose drag finds one, and the same Remove group fills the selected objects ([AI tools in Develop](ai-tools-workspace.md#object)). Under Remove and Object one line names the kind (`Paint over what to remove`, `Point at an object to remove it`), and a kind whose setup has not run carries a download glyph (↓). Turning the experiment off while Object is chosen returns the band to Remove.
3. **On this photo** (a group rule): the stack, one 26 pt row per correction, the last applied first. Each row has a drag grip, the kind's icon, the name, a short description (`spot · auto`, `stroke · set source`) and the opacity. Hover replaces the opacity with a delete button. The selected row is tinted, and a second press on it deselects. Every slider's value can be typed as on any module slider: press the number, type it (Size in pixels, Feather and Opacity as 0 to 100) and press Return; a value outside the declared range stays open under its reason, Escape closes it with nothing sent, as does selecting another correction. A drafting correction appears at the top in italics with `painting…` until it commits.
4. **Footer**: the count against the limit once it is within ten of it (`93 of 100`).

Dragging a row reorders the stack. An accent line marks where it will land, and the release commits `Reorder Heal 2`. The row menu offers Heal, Clone, New automatic source, Move up, Move down and Delete. Selecting a row (or stepping with `↑`/`↓`) selects its correction on the canvas and, at a percentage zoom, pans the photograph with `view.set` until its pin is inside the view, centred on the axis it left; at Fit, where everything is in view, nothing moves. Selection is desktop view state; it writes no entry and is not part of `session.state`.

Display units: **Size** is the brush diameter in upright-content pixels (`2 × radius × content height`), so it does not change with zoom or crop. Feather and Opacity are 0–100. The stored fields are unchanged.

## Keys

The keys act in Corrections mode only when no text field has focus, and they follow the [Masks panel's keys](masking-workspace.md#keyboard) where the two overlap.

| Key | Does |
| --- | --- |
| `Q` | Enter or leave Corrections |
| `⌫` / Delete | Delete the selected correction (`Delete Heal 5`), leaving nothing selected |
| `/` | Give the selected correction the next-ranked automatic source (`New source Heal 5`). Repeating it steps further down the ranking, and changing the selection starts again from the top |
| `↑` / `↓` | Select the correction above or below in the stack |
| `⌥↑` / `⌥↓` | Move the selected correction up or down the stack |
| `[` / `]` | The next spot's size down or up by 10%; with `⇧`, its feather by 10. Deselects first |
| `H` | Hide or show pins and outlines (the existing handles key) |
| `⌥`-click, `⌘`-drag, `⇧`-click | Set the source, place with a dragged source, straight stroke (see [the canvas](#the-canvas)) |
| Escape | Undo one level at a time: cancel the held gesture, then deselect, then clear a set source, then leave the mode. In Remove and Object a running generation is cancelled first and the selection is cleared before the mode is left; Object puts an armed Paint shadow down, then pins or the Nothing notice, before the selection |
| Return | In Object: use the chosen pins, remove a stroke that found nothing as Remove's painted selection, or generate a selection that is ready |
| `⇧`-click, `⌥`-click (Object) | Add the outlined object to the selection; take the selected object under the pointer away, with no request |

Undo, redo, zoom, Space-drag panning and Compare (`\`) behave as everywhere else.

## Automatic sources

An automatic source is resolved **once, when the correction is created or when `/` asks**, and stored as an ordinary offset. A later upstream edit never moves it, so the saved recipe renders the same way everywhere. The offset is computed by a deterministic, model-free search in the core:

- **Input**: the repair-stage input before this operation, the same prefix that Clone samples, read at a reduction where the destination's footprint is 32 to 64 px across, never above full resolution.
- **Candidates**: offsets at 1.5, 2.25, 3.25 and 4.5 times the footprint's extent (the radius for a spot; for a stroke, half its bounding-box diagonal plus the radius), in 24 directions. A candidate is dropped when its source footprint, with feather, leaves the content frame, overlaps the destination footprint, or would read outside the bounded source window.
- **Score**: the difference between the ring just outside the destination and the ring just outside the candidate source, plus the difference in texture energy between the candidate's interior and the destination's ring, plus a small distance penalty. The lowest score wins, and ties go to the nearer candidate and then the smaller angle. The colour domain, ring width and weights are frozen in the numerical study with independent fixtures: synthetic textures whose correct answer is known, and corpus cases for photographic review.
- **Cost**: the search runs on a render worker, never on the UI or catalog owner thread. It is bounded by the candidate count and the reduced ring samples, and its 24/60 MP time on the M4 is measured with the brush.

When no candidate survives, the result is an explicit `no-source` outcome, which the desktop shows as the [notice above](#drafts-and-notices).

## Programmability

Every gesture above has a semantic equivalent through the same command service:

| Gesture | Request |
| --- | --- |
| Click, stroke, `⇧`-click | `edit.add-correction {points, mode, radius, feather, opacity}` with `source-x`/`source-y` **omitted**: the command service resolves an automatic source on a render worker against the request's revision, then commits. The result returns `operation`, the resolved `source-x`/`source-y` and `source-origin: auto` |
| `⌥`-click then paint, `⌘`-drag | The same with `source-x`/`source-y` supplied; `source-origin: set` |
| Drag pin | `edit.update-correction {operation, points}` with the translated path (a new content-addressed stroke); the source position is preserved, so the offset is recomputed |
| Drag source | `edit.update-correction {operation, source-x, source-y}`; `source-origin` becomes `set` |
| Size handle, row sliders, kind | `edit.update-correction {operation, radius / feather / opacity / mode}` |
| `/`, New source | `query.correction-sources {asset, operation, count ≤ 8}` returns ranked `{source-x, source-y, score}` without writing anything; the client then sends `edit.update-correction` with the next one and `source-origin: auto` |
| `⌫`, Delete | `edit.delete-correction {operation}` |
| Row drag, `⌥↑`/`⌥↓`, Move up/down | `edit.reorder-correction {operation, index}` |
| Band reset | `edit.reset-corrections` |

`query.correction-sources` also accepts `{points, radius}` without an operation, so an agent can inspect candidates before adding. `source-origin` (`auto` or `set`) is stored on each operation so rows and the API can say where a source came from. The display name (`Heal 5`) is presentation: kind plus operation ID. History labels use it. Canvas selection, hover, the set source and the next spot's settings are desktop view state, as mask selection is.

## Capacity

Dust spotting and distraction removal routinely need dozens of corrections, so a photograph holds **100 corrections**, checked before a draft starts, with the `resource-limit` refusal above. The repair pass evaluates many operations in one dispatch from a bounded operation table ([rendering](corrections.md#rendering)). The band and the refusal use the limit the core declares; the number is never hard-coded in the desktop.

## Visual language

Overlays are white with a translucent dark under-stroke, so they read on any photograph. The accent marks only the selected pin, a set source and the drafting correction's name. Outlines are 1.25 pt, source outlines are dashed 4/3, and the arrow is 1.1 pt. Like the mask overlay and clipping colours, these overlay colours are never themed. Pins and handles keep their point size at every zoom.

## Lessons

An interim panel was tried and rejected. It selected saved operations by typing their numeric IDs, edited the source as numeric X/Y offsets, used right-click to choose a source, had no on-image selection and no keyboard deletion, and stopped at eight operations. Its failures shaped the principles above: creation was ambiguous, IDs leaked into the interface, and corrections could not practically stack.

## Outstanding work

Nothing in this design is missing from the desktop. The interaction timing on the M4 (see [Acceptance](#acceptance)) has not been run; the owner's blinded review of the automatic source is recorded in the [numerics](corrections-numerics.md#the-corpus-review). The `raw-corrections` scenario runs the journeys on each supplied RAW, the overlay through the Z6's and Air 2S's lens profile warp among them ([performance](../specs/performance.md#corrections-qualified-on-the-m4)).

## Acceptance

The background-only `corrections` smoke scenario covers each journey with correlated state, log and capture: click spot with automatic source, painted stroke, `⇧`-click, `⌥`-click then live-painted Clone, `⌘`-drag, selection by pin and by row, pin drag, source drag, spot resize, `/`, `⌫`, row drag and `⌥↑`, `H`, the Escape order, a stroke stacked across an earlier correction whose pixels show that it sampled the earlier repair, the no-source notice and the limit refusal. Each committing gesture is checked as exactly one entry with the label above. UI/API parity is verified per row of the [programmability table](#programmability). The automatic search has exact reference fixtures for its candidate set, rejection rules, score and tie-break. Overlays are checked by the scenario through a 16:9 crop, a straighten and a Perspective warp: after each, the core's own `render.transform` places every pin and a selected spot's outline, the desktop's retained map must agree, and the capture with pins and outline shown must differ from the capture with them hidden (`H`) at those places. The Locate journey moves an original while the editor is not running, records it missing with `source.check`, locates it from Select's Missing originals at the moved file of the same bytes, and opens it to find its Clone intact and rendered. Interaction latency (input to overlay, from the overlay canvas's logged first draw after each message, release to repaired frame, handle drag and the automatic search) is measured with the brush on 24/60 MP JPEG and qualified RAW on the M4; it has not been run.

## Decisions

1. **Capacity**: 100 corrections per photograph (above).
2. **A set source persists**: it is used by following corrections until **Auto** or Escape, as Photoshop's aligned clone does.
3. **Moving a correction keeps its source in place**, as in Lightroom.
4. **A stroke's pin is at its first point**, as in Lightroom.
5. **Modifiers**: `⌥`-click sets the source, `⌘`-drag places and pulls out a source, and `⇧` draws straight strokes.
