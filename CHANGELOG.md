# Changelog

Each release's notes include its section here. A pre-release such as `v0.2.0-rc.1` uses the section of its version, `0.2.0`.

## 0.4.0

Photographs you have already edited look the same as in 0.3.0. If you are updating from 0.2.2 or earlier, some of them will look different: 0.3.0's section in the changelog lists which.

### New tools

- **Black and white** joins the Colour mixer as a tab of its own: convert with one switch, then set how light each of eight colours turns, or let **Auto mix** set them for the photograph. Works inside masks, and black-and-white Lightroom presets now import.
- **Drag on photo** in the Colour mixer moves a colour without your naming it: press on the sky and drag up or down to change its hue, saturation, luminance or black-and-white grey. The Tone curve has it too, under its region sliders, for lightening or darkening the tone you press on.
- **Red, green and blue curves** join the Tone curve beside Luminance, and presets that use them import whole.
- **Region sliders** in the Tone curve lighten or darken Highlights, Lights, Darks and Shadows, with movable splits, and import from Lightroom presets.
- **Calibration** joins the Colour mixer: a hue and saturation for each of the red, green and blue primaries, and a shadow tint. Lightroom presets that use Camera Calibration bring it with them.
- **Point colour**, a new section after the Colour mixer, shifts the hue, saturation and luminance of up to four colours you pick in the photograph and leaves the rest alone. Works inside masks.
- **Profiles**: import a `.cube` LUT, such as a film emulation, in Presets and apply it with a click. The new Profile section names it and sets how strongly it shows, from 0 to 200.
- **Display P3 and Adobe RGB export**: the Export sheet's new Colour row writes Display P3 or Adobe RGB as well as sRGB, keeping stronger colours of a RAW photo that sRGB cuts off.
- **Soft proof**, in the Export menu, shows the photograph as a printer or a press will print it. Choose the ICC profile your print shop or paper maker supplies, and show the paper's white and the ink's black if you like. Your edits and exports do not change.
- **Reference photo**: right-click a photograph in the filmstrip, or press `⇧R`, to keep it beside the one you are editing.
- **Compare selected photos**: select several photographs in Select and press `C` to see up to nine together, then pick the keepers without leaving.
- **Highlights** in Vignette keeps lamps and windows bright while the corners darken, and comes in with Lightroom presets.
- **Copy the crop, perspective and masks** to other photographs: check them under From the photo itself in Copy settings, then paste as usual.
- **Auto Sync**: select several photographs in the filmstrip, turn on Auto Sync, and each change you make to the open one is made to the others.
- **Crop guides**: press `O` while cropping for golden ratio, diagonals, triangles, a spiral or a grid instead of thirds, and `⇧O` to turn them.
- **Colour fringes** in Lens correction lines red and blue up with green again where the lens put them apart, toward the corners. **Auto** measures the fringes from the photograph, and Lightroom presets that remove chromatic aberration bring it with them.
- **AI noise reduction**, a new section after Detail, cleans the noise out of RAW photos taken in low light while keeping their detail. Choose **Fast**, or **Best quality**, which takes several times longer and helps most on Fujifilm photos. Both run on your computer, and each downloads its model the first time you use it.
- **Lens blur**, a new section after Detail, blurs what is in front of and behind your subject, as a wide aperture would. A model that runs on your computer finds the distances, and you choose how strong the blur is and click on what should stay sharp.
- **Lens vignetting** in Lens correction brightens corners the lens left dark, and imports from Lightroom presets.
- **Creator and Copyright** in the Export sheet write your name and copyright line into the files you export. Save them in a preset to use them every time.
- **Defringe** in Lens correction fades purple and green edges, such as branches against a bright sky, with a range of hues for each.
- **Auto** beside Straighten levels a photograph by its horizon or longest straight line.
- **Auto upright** in Perspective stands up buildings that lean together when the camera was tilted. **Full upright** also squares a wall photographed from the side.
- **Guided upright** beside it squares the picture by lines you draw: drag along two to four edges that should be upright or level. **Rotate** joins Horizontal and Vertical.

### Files that now open

- **PNG and TIFF files open** beside JPEG and RAW, 16-bit ones included. They are edited at 8 bits, and your original is not changed.
- **HEIC photographs open**, as iPhones save them, with their colour, orientation and date. On Linux this uses the libheif your system has, and Luxforge tells you what to install if it is missing.
- **Display P3 and Adobe RGB JPEGs open**, iPhone photographs among them. They are converted to sRGB as they open, and your original is not changed. The grid and loupe show the same colours.
- **JPEGs with extra data after the picture open**, as some phones write them.
- **A new photograph is no longer refused on Linux** as the original of one whose file you had deleted.

### Removing and repairing

- **Object** is on by default in Corrections and in New mask: point at something to remove it or mask it. The first use offers to download the model it needs.
- **Object** outlines small things more closely: a small object you click on a large photograph is looked at again close up before it is selected.
- **Remove and Object** take an object's shadow and reflection away with it and draw the object back in far less often. This needs one more download, 2.1 GB, which **Set up** offers.
- **Remove and Replace** are much faster on a Mac: a large area takes about a minute to remove on an M4 Pro, rather than 2, and about 75 seconds to replace.
- **Replace** runs on computers with 16 GB of memory, where it needed 24 GB.
- **Heal and Clone** line their automatic source up with an edge that runs through the brush, such as a shoreline or a roof. Repairs you already made are unchanged.

### Masks

- **Brush size** reads in the photograph's pixels, and its slider gives small and large brushes equal room; most of the useful sizes used to sit in its first tenth. `[` and `]` change the size by a tenth at a time, as they do in Corrections.
- **Painting quickly loses no strokes.** A stroke begun while the one before it was being saved was dropped; it is now kept and drawn next.
- The mask overlay stays on screen from one stroke to the next. It used to blink off after each stroke.
- A stroke the mask has no room for is dropped with a message, and the brush stays in your hand.
- You can build up far more painting in one brush: 256 strokes instead of 64, and four times as many passes over one spot.
- A brush's strokes fold into one line under it, so the brush's controls stay put while you paint. Press the line to list and delete strokes.
- **New mask** works whatever Add component is set to. The Add, Subtract or Intersect beside Add component now says its name and applies to the next component only.
- The pointer no longer sits on top of the brush circle, and a gradient's handles take the one nearest the pointer.
- Messages about mask limits say plainly what is full and what to do.

### Adjustments and presets

- **Auto** no longer pulls every photograph to the same brightness, so a bright beach stays bright and a night scene dark. Photographs you already ran Auto on keep their values.
- **Crop** offers 5:4. Trying one ratio after another, or pressing Swap repeatedly, no longer shrinks the frame, and a new 1:1 crop is exactly square, where it could be a pixel off.
- **Lightroom presets** bring their sharpening and noise reduction, which imports used to leave out. Import a preset again to get them.

### On by default

- **Arranging your modules** is on by default: hide, reorder and install tools in Settings › Modules, or from a section's right-click menu.
- **Grain** is on by default, after Vignette. Turn it off in Settings › Experiments.

### Interface

- With several photographs selected in a folder or on a card, the Info panel picks or unpicks them all. Its preview of one photograph is sharp.
- An empty Select view offers **Add a folder**.
- Copy settings lists its tools in the tools panel's groups, and shows a tool copied only in part with a dash.
- The title bar keeps **Open** and **Export** in a small window.
- A filmstrip photograph no longer stays blank after you open a file.
- Undoing a crop at 100% or closer no longer leaves part of the photograph without full detail.
- Corrections has one set of sliders, which set the next spot or the one you select.

### Performance

- Photographs with several edits or masks reach full quality sooner and export faster, most of all with small masks.
- Switching to Fit and quickly back to 100% keeps the photograph on the GPU, where it could hand that picture to the processor and take several seconds to turn sharp.
- **Select** opens, filters and sorts large folders and catalogs faster, and its grid fills on more processor cores.
- **Holding an arrow key** in Select's loupe prepares more photographs ahead, so fewer RAW frames are skipped.
- **Auto** in Basic and range masks on a whole photograph work faster.

## 0.3.0

### Some of your edited photographs will look different

Your edits are kept exactly as you saved them, and originals are never changed, but this version draws some of them differently, on screen and in new exports. There is no setting for the old look. A photograph looks different if it uses any of these:

- **Dehaze**, **Texture** or **Clarity**
- **Sharpening** or **Noise reduction**
- **Blacks** above 0
- a vignette with **Roundness** below 0
- straightening, **Perspective** or a lens correction, where fine detail is slightly sharper; many RAW files get a lens correction by themselves when first opened
- a RAW file with **blown highlights**, even without edits

Files you have already exported stay as they are. To keep the old look of a photograph, export it before you update. What changed in each is under Image quality below.

### Cameras and cards

- **Copy to a folder.** With a card or a connected camera shown in Select, **Copy all to folder…** copies every file on it, videos included, into a folder you choose, in the card's own folder layout, without adding anything to the catalog. Select some photographs or apply a filter and it becomes **Copy N selected to folder…**; filtering to RAW copies the RAW files alone. Copying again skips what is already there, never replaces a file and never writes to the card.
- **Develop copies picks off a card.** Develop N copies picks from a card into one originals folder (Settings › General, `~/Pictures/Luxforge` by default), in a dated folder per capture day, verified before the catalog points at them. Leaving them on the card is still offered.

### Experiments

- **Connected cameras and phones** (the `sources.devices` experiment, off by default, macOS) lists a camera or phone connected by cable in Select beside cards. You browse and pick from it in place while the Mac is still reading it, and Develop N copies the picks to the originals folder. Nothing on the camera is ever changed. A camera held to USB 2 speed by its cable or a hub says so, since a USB 3 cable may copy several times faster. It has been checked against one camera, a Fujifilm X100VI; phones are untested.

### Controls

- Pressing a slider's handle no longer changes its value, and holding Option (Alt) while dragging moves it at a tenth of the speed.
- Zoom keys, stops and typed percentages keep your place instead of jumping to the photograph's top-left corner. Cmd/Ctrl+wheel zooms at the pointer, a double-click goes between Fit and 100%, and dragging the photograph pans it.
- While you crop, the crop bars no longer cover the photograph, and the crop's handles are no longer cut off at its edges.

### Interface

- Messages, settings and notices say what happened and what to do in plainer words, and History, group captions and the capture information show less that you do not need.
- The Performance section starts closed. Once you open or close it, it stays that way.

### Image quality

- Blown highlights in RAW photographs no longer turn pink or magenta on Fujifilm X-Trans files, and Nikon, Sony, Canon and other Bayer files keep up to about a stop more red and blue detail in bright areas when you lower Exposure or Highlights.
- Clarity and Dehaze no longer draw bright or dark rims along strong edges, and raising Blacks no longer turns shadow noise into coloured speckle.
- **Dehaze** takes haze off evenly instead of darkening the whole photograph and turning its shadows harsh, and negative values now add haze that thickens with distance. +100 is gentler than before.
- **Texture** works on fine detail and leaves strong edges alone, and **Clarity** below 0 gives an even, soft glow instead of a grey, smeared look.
- **Noise reduction** removes grain and coloured blotches in high-ISO photographs across its whole range, more in the shadows, and **Sharpening** keeps getting stronger to the end of its slider without dark and light outlines.
- The vignette's **Roundness** below 0 clears the corners instead of blackening the sides.
- Straightening, perspective and lens corrections keep fine detail sharper.

### Fixes

- With the **AI object picking** experiment on, a click on an object is no longer occasionally lost when the model has just been unloaded after sitting idle.

### Performance

- Painting a mask that uses Clarity, Texture or Dehaze redraws only what the stroke can change, so it keeps up better on heavily masked photographs.
- Heavily masked photographs edit faster: a masked slider redraws only what its mask covers, dragging tone or colour under Dehaze no longer reads every pixel of the photograph each frame, a masked slider or brush stroke on a photograph that uses Dehaze no longer redraws all of it unless it changes the haze colour, and masks that cover part of the view take less graphics memory at 100%, so fewer drags there turn soft.
- On a photograph with more edits than the GPU can redraw as you drag, the picture is drawn softer for the rest of the drag so it keeps up, and is sharp again when you let go. The status bar says so, and lighter edits stay sharp throughout.
- At 100%, a heavily edited photograph that needs more graphics memory than the editor allows itself is still drawn by the GPU once you let go, where it used to take the processor several seconds. On a graphics card with about 2 GB of memory it can still take several seconds to turn sharp, and starting another drag before then can hand that picture back to the processor.
- After a change late in a heavily edited photograph, such as its vignette or crop, the full-quality picture comes back several times sooner.
- Lossless compressed Fujifilm RAW files and Canon CR3 files open faster: their sensor data unpacks on several processor cores at once.
- Dragging Detail's noise-reduction sliders redraws less each frame, so it keeps up better at 100%.
- Machines without a usable GPU render Basic edits faster. Air 2S lens corrections, HDR merges and compressed TIFF exports take less time.

### Security

- The sandbox that runs external modules moves to Wasmtime's long-term support release, 48.0.12, which fixes about 25 reported issues, and the libraries that read JSON, URLs and ZIP archives are updated for theirs.

## 0.2.2

### Security

- SQLite is updated to fix a reported vulnerability (CVE-2026-119375, RUSTSEC-2026-0459) in the copy Luxforge builds in for its catalog.
- The sandbox that runs external modules is updated for three reported issues (RUSTSEC-2026-0422, RUSTSEC-2026-0423 and RUSTSEC-2026-0424).

### Privacy

- **Optional usage statistics.** Release builds now ask once, on the first launch after updating, whether to share usage and performance statistics with `api.luxforge.app`. Sharing stays off unless you choose **Share statistics**, and Settings › Privacy changes the choice at any time. Reports are timed usage events with approved app, OS, CPU, GPU and memory details; they never include your name, IP address, photos, filenames, metadata or editing values.

### Export

- Exporting the same photograph twice gives byte-identical files: the embedded sRGB profile no longer carries the moment it was written.

### Experiments

- **Grain** (the `grain` experiment, off by default) adds film grain after the vignette, with Amount, Size and Roughness. Lightroom presets carry their grain settings over.
- **Module manager** (the `modules.manager` experiment, off by default) adds Settings › Modules, where you group, switch, reorder and lock the tools panel's modules, and installs, reviews and uninstalls external adjustment modules.

## 0.2.0

### Agents

- **`luxforge-mcp`**, an MCP server for the editor, ships beside `luxforge-ctl` in the macOS app and the Linux payload. It drives a running desktop's live session, or a catalog of its own with `--headless --catalog PATH`, and refuses a catalog a desktop has open.
- `luxforge-mcp --tools` offers one typed tool per method. Each tool's input schema is generated from the parameter vocabulary, and its annotations say whether it reads or changes. The server tells clients when the list changes.
- `luxforge-mcp config CLIENT` prints the configuration for Claude Code, Claude Desktop, Codex, Cursor or generic MCP JSON. It never writes another application's files.
- **Settings › Agents** shows this build's `luxforge-mcp` and each client's configuration, with Copy. It lists the connected clients, and Disconnect ends a connection.
- `schema.list` marks each method's authority, effects and images. Live clients are named and listed through `session.clients`.

### AI tools

- **Setup with one consent.** Each AI tool declares the models it needs. The desktop shows a setup line per tool and one setup sheet that asks once for everything missing. Settings › Models groups models by the tools that use them.
- **Corrections › Object** (behind the `ai.analysis` experiment, off by default) picks objects to remove. Hover outlines an object and a click selects it, with up to eight objects per removal. Paint shadow brushes in an object's shadow so it goes too. Generate fills the joined region.
- **Masks › Object…** (behind the same experiment) adds a picked object to a mask as a model component, with Recompute and Keep on a stale component.
- Generative fill is always available; it no longer needs a feature flag. While a generation is running, a notice pinned to the tools panel says the editor may be slow.
- Fixes from qualification on the M4: a small object keeps its removal region, and a point on a small object picks the object, not what surrounds it. A selection too large to fill is refused in a plain status line. Status lines and hover outlines no longer lag behind the selected tool and object.
- A Remove stroke is drawn at the brush's current size while you paint it, not at the size of the selection already painted.

### Workspace

- Luxforge launches into Develop where you left it: the same catalog folder and photograph. If the folder is gone, the photograph opens with its own folder.
- Select's Info panel shows the selected photograph's preview, in a box that does not shift when the preview arrives.
- Select's title bar has the Settings gear, and Cmd+, shows Settings in Select too.
- With no Develop folder chosen and no photograph open, `D` in Select develops the picks in view, as **Develop N** does.
- All 22 of Omarchy's built-in themes are built in, not only six of them.
- Range masks are always available. Feature flags are reduced to developer mode and `ai.analysis`.
- Updates follow the default and pre-release channels without a flag, and `update.status` no longer reports `prerelease_channel`.

### Downloads

- **ARM64 Linux.** Each release adds `luxforge-VERSION-linux-arm64.tar.gz`, built on Ubuntu 24.04 for ARM64 like the x86-64 tarball, for ARM64 machines and virtual machines such as Linux on an Apple silicon Mac, with its own update feed. Like the x86-64 build, it has no native GPU, Wayland, X11 or installation qualification yet.

### Brand

- A new app icon, the Midtone mark on a graphite tile, with drawn cuts at 16 and 32 pixels.
- The empty Develop canvas shows the Midtone lockup, with a short animation as it appears.

### Security and dependencies

- Tokio 1.53.3, for RUSTSEC-2026-0386.

## 0.1.0

- The first pre-release build candidate.
