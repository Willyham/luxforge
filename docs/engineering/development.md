# Development, verification and packaging

Build, editor and verification tooling uses Rust: `cargo xtask <command>`. Commands reject unknown arguments and pass paths to child processes without shell interpolation. `cargo xtask help` lists those commands. The optional [extended camera corpus](#extended-camera-corpus) uses Python and AWS CLI for cloud transfers.

The Cargo alias starts `xtask-cli`, a small Rust package independent of image libraries, native
codecs and the photo core. Repository checks, formatting, Clippy, tests, builds, audits and
quick verification run through it. Quick starts `check --quick` directly and writes the same
verification reports as the full tool. The workspace check itself still builds and tests the
photo tools. A supplied RAW manifest always goes through the full validator, even on quick.
Commands that need photo processing build and run the full `xtask`
package through Cargo, preserving OS-string arguments, the debug/release profile and exit
status. Explicit `cargo run --release --locked --package xtask -- ...` commands run the full
`xtask` package directly. Both packages share the same repository, policy and test-runner library;
their unit tests have one owner and whole-workspace verification includes both packages.
See the [startup contract](../design/xtask-startup.md).

For focused tests, use `tools/cargo-cached test -p xtask-cli FILTER` for repository,
policy, test selection, launch helpers, verification execution and reports. Use
`tools/cargo-cached test -p xtask FILTER` for photo, evidence and verification plan changes.
Ordinary workspace tests include both.

## Setup

Install Git and Rust through rustup plus the platform prerequisites in [platforms](platforms.md). Nothing here installs system tools silently.

```sh
rustup toolchain install 1.96.0 --profile minimal --component rustfmt --component clippy
cargo xtask doctor
cargo xtask check
cargo xtask build --release
```

Doctor reports missing tools and the graphics environment without installing anything; it does not prove a desktop or GPU is available. The first build fetches pinned crates and needs network.

### ONNX Runtime

`luxforge-onnx` links ONNX Runtime 1.28.0 statically through `ort` 2.0.0-rc.13, and ONNX Runtime is not built from source. On the first build for a target, `ort-sys`'s build script downloads pyke's prebuilt static archive over HTTPS (about 9 MB on macOS, 10 MB on Linux and 31 MB on Windows), refuses it unless its SHA-256 matches the table in `ort-sys`'s own source, which the lockfile's checksum pins, and extracts it under the user's cache (`~/Library/Caches/ort.pyke.io/dfbin/<target>/<sha>/` on macOS, `$XDG_CACHE_HOME/ort.pyke.io` or `~/.cache/ort.pyke.io` on Linux, `%LOCALAPPDATA%\ort.pyke.io` on Windows). Later builds, including clean ones and every worktree, reuse that copy and need no network; an offline first build fails at `ort-sys` with the download's error. Nothing is downloaded at run time.

The features chosen in `crates/luxforge-onnx/Cargo.toml` choose the archive: `coreml` on macOS, `directml` on Windows (pyke's Windows archives always carry DirectML, which loads the system's `DirectML.dll`), none on Linux, which is CPU only. pyke publishes no `x86_64-apple-darwin` archive, so an Intel Mac build fails at `ort-sys`. On Linux the build script's download uses the platform's TLS through `openssl-sys`, so building needs `libssl-dev` (or the distribution's equivalent) and `pkg-config`, as [platforms](platforms.md) lists.

`cargo xtask check-repository` pins what the build may take, in `xtask/src/onnxruntime.rs`, and fails naming the difference: the `ort` and `ort-sys` versions and lockfile checksums; ONNX Runtime's version; the URL, length and SHA-256 of the archive for each of the four graph targets, read from the locked `ort-sys` source's `dist.tsv` and held to the pinned values; the `ort` features the workspace and `luxforge-onnx` enable; and no `ORT_LIB_LOCATION`, `ORT_LIB_PATH` or other `ORT_*` override in the repository's Cargo configuration, which would link another library. Updating ONNX Runtime means bumping `ort` in the workspace manifest, re-pinning the table from the new `dist.tsv` and running `cargo xtask onnxruntime-attestation --output NEW_DIR`, which downloads each pinned archive, checks its length and hash and verifies its GitHub build attestation (SLSA provenance v1 from `pykeio/ort-artifacts`'s `build-runner.yml` at the pinned source revision) with `gh attestation verify`, writing `attestation.json`. The check does not run in CI, because it needs network and `gh` credentials. The licence and the bundled libraries' notices are in `crates/luxforge-onnx/notices/`, with provenance in `crates/luxforge-onnx/THIRD_PARTY.md`; `cargo xtask inventory` copies them beside the other native notices.

The unit tests build their own two-node model. One ignored test needs real models: `cargo test -p luxforge-onnx -- --ignored` opens the pinned EfficientViT-SAM L0 on the CPU and on Core ML over its fixed copies (macOS) and compares their masks, reading the models from `LUXFORGE_ONNX_MODELS` or the main checkout's `private/models/object-removal`; it fails rather than skips when they are missing.

### stable-diffusion.cpp

`luxforge-diffusion` builds stable-diffusion.cpp `master-956-1b0ba10` and its ggml `d25b121c` from the pinned subsets in `crates/luxforge-diffusion/vendor/` with the `cc` crate alone, as `luxforge-raw` builds LibRaw: no CMake, Python, network access or second build system, so it needs only the C and C++ compiler [platforms](platforms.md) already asks for (Xcode's command-line tools on macOS, `build-essential` on Linux). On macOS it compiles ggml's Metal backend, with the Metal kernels embedded in the binary and compiled by the system at first use (about 16 s once per machine, cached by the system after that); on Linux the CPU backend alone. Windows compiles no native code, and the crate offers no backend there. The objects are archived as one static library, since GNU ld resolves an archive only against those after it and these parts call each other both ways. The Linux CI lane builds the CPU runtime within `cargo xtask check` and runs the crate's unit tests, but no generation; the same build and tests pass in an arm64 Linux container (Debian trixie, GCC 14), and the crate cross-compiles and links for x86_64 Linux there. The native objects are not cached by `sccache`; Cargo rebuilds them only when `native/` or `vendor/` changes. `crates/luxforge-diffusion/THIRD_PARTY.md` records the vendored files, their inventory hashes, the build flags and the one staged source change; `cargo xtask inventory` copies the licences beside the other native notices, and `check-repository` keeps the runtime out of the core (`core-links-no-runtime`) and lists the crate among the shipped sources its other rules hold.

The unit tests need no model. Three ignored tests need the pinned klein files from `LUXFORGE_GENERATIVE_MODELS` or the main checkout's `private/models/generative`, and fail rather than skip when they are missing: `cargo test -p luxforge-diffusion --release -- --ignored` reproduces the AI harness's 1024 px removal candidate byte for byte from its dumped input (`LUXFORGE_GENERATIVE_HARNESS`, by default the harness run under `private/object-removal/evidence/task-013/harness/`) and cancels a generation at its next step, and `--test loopback_install` installs both klein resources over a loopback HTTP server through the real transport into a temporary data root (about 5.2 GB copied), then loads both runtime slots. Run them one at a time on a quiet host: each holds 5 to 9 GB and a generation takes about 2 minutes.

## Commands

| Purpose | Command |
| --- | --- |
| Environment report, with the graphics adapters a built release editor sees | `cargo xtask doctor` |
| Ordinary local/CI checks: repository links and task plans, formatting, Clippy, slow tests and doctests; native watcher delivery is separate; `--no-lint` leaves Clippy out, as CI's check lanes do, whose release lanes run it | `cargo xtask check [--no-lint]` |
| The same without slow tests, doctests or native watcher delivery, what the quick tier runs | `cargo xtask check --quick` |
| The quick tier with its summary, with no release build | `cargo xtask verify --tier quick --output NEW_DIR` |
| A whole verification tier with one summary | `cargo run --release --locked --package xtask -- verify --tier quick\|rendered\|timing\|full --output NEW_DIR [--jobs N] [--binary PATH] [--manifest FILE]` |
| Required native watcher delivery and recovery gate; run for watcher changes and each release platform | `cargo xtask test --native-watchers` |
| Individual steps | `cargo xtask check-repository`, `fmt`, `lint`, `test [--quick\|--native-watchers\|--build-only\|--doc\|--shard I/N [--nightly]]`, `build [--release]` (the editor, the headless `luxforge-json`, the live-session client `luxforge-ctl` and the MCP server `luxforge-mcp`) |
| Run the editor, release build | `cargo xtask develop [--catalog FILE] [--open PATH] [--data-root DIR]` |
| Run a lightly optimized debug build, debugging only | `cargo xtask develop --debug ...` |
| Run an agent's editor check without taking focus (macOS) | `cargo xtask develop --background --catalog FILE [--open PATH] [--binary PATH]` |
| Display-independent acceptance of what `cargo test` cannot prove at the same layer: the Basic and histogram, field-patch conformance (in release), Presence, mixer, vignette and grain, Tone curve and masking chapters | `cargo run --release --locked --package xtask -- editor-acceptance --output NEW_DIR` |
| Core timing on a real-sized JPEG; `--lens-only` accepts JPEG or RAW and measures profile queries, commits, matched exact renders, point picks, serial export and cancellation | `cargo run --release --locked --package xtask -- editor-performance --source JPEG --output NEW_DIR [--samples N]`; for Lens, `--lens-only --source JPEG\|RAW` |
| Headless Detail full render/export, reopened-owner neutral picks, first/later colour-limited draft ticks and neutral source sharing; accepts the planned 24 MP or 60 MP JPEG | `cargo run --release --locked --package xtask -- detail-performance --source JPEG --output NEW_DIR [--samples N] [--case all\|render\|export\|points\|sharing]` |
| Detail value-mask input grids through the production coverage evaluator: dense overlay 2880×1800 and sparse thumbnail 28×19, first build and mask-amount-only reuse | `cargo run --release --locked --package xtask -- detail-grid-performance --source JPEG --output NEW_DIR [--samples N]` |
| Desktop slider/curve-to-presented-frame and settled-histogram timing, peak RSS, scratch and idle CPU; `--zoom` selects a percentage view, `--moving-pan` interleaves pan with a paced burst, `--mode crop-start` times opening a crop draft and reads its memory, `--mode pick` a range pick, `--mode auto-tone` Auto tone's input to its entry and frame, and `--mode minimap` a drag of the minimap's rectangle ([evidence scripts](#evidence-scripts)). `--curve-layer` commits a nonneutral global Tone curve before a numeric-source workload, independently of the `--control curve` gesture target. `--detail` commits moderate sharpening 60, luminance 40 and colour 40 before the gesture. `--presence` commits a Presence layer with all three fields at +100 before a drag, commit or crop-start. `--lens` selects the first eligible offline profile through the desktop control, with explicit acknowledgement for a JPEG; `--perspective` seeds +20 horizontal and -10 vertical. `--action`/`--parameter` measure another drafting slider in place of Basic exposure: a field-patch slider (presence, mixer, vignette, ...), or the RAW white balance `set-raw` `temperature` or `tint` over a RAW `--source`. `--control curve` drags the developer proof curve; with `--action set-curve --parameter luminance` (any curve parameter of a non-developer field-patch action) it seeds the Tone curve with `[[0, 0], [0.5, 0.5], [1, 1]]` and drags that mid-tone point instead, in drag or commit mode. Every frame is timed on the path that drew it, GPU or CPU, and reported with its path and reason; `--warm MS` leaves the editor alone before a drag so the committed stack's GPU programs compile, `--contend N` queues N exports, which the GPU tile worker streams beside a drag, and `--idle` also checks idle once the release's committed picture has settled. `--reference-renderer` launches the editor with `--no-gpu-render`, refusing its GPU stage, so the reference renderer draws every frame of a drag, commit or stroke: the same build's baseline for a GPU run. In paint mode `--masks N` (1 to 16, the masks a recipe holds, the brushed one among them) adds radial masks across the frame after the brushed one, each holding the masked exposure, made and adjusted through the actions with the mask named so 16 masks fit the script's 64 steps, and `--mask-presence` gives every mask a masked Presence layer of Clarity 50 and Texture 40 — the cap of 16 masked spatial layers, read from the core — and `--presence` commits a global Presence layer of Texture 25 and Clarity 20 under them; the run's deadline allows 5 s for each mask after the first. `--window WIDTHxHEIGHT` opens the editor's window at that many logical points, such as `1728x1080` for a full-screen Fit stage on the M4's 3456 × 2160 display. `--usage off\|fast\|slow\|offline` (drag and commit only) runs the launch with usage statistics test eligibility over an isolated configuration, opted out (`off`) or opted in with a loopback receiver that accepts at once (`fast`), holds each request open past the transport's timeouts (`slow`) or is not listening (`offline`); the statistics clock is moved past the first window just before the gesture, an opted-in launch waits for that window's attempt at the end and an opted-out one for collection to read off, every mode then observes six seconds so each launch outlives the picture at rest, and `usage-receiver.json` and the report's `usage` record the receiver's requests, `usage.read`'s diagnostics and the close after the shutdown event (`close_after_shutdown_event`). | `cargo run --release --locked --package xtask -- editor-latency --source JPEG\|RAW --output NEW_DIR [--binary PATH] [--samples N] [--mode drag\|commit\|burst\|paint\|hover\|crop-start] [--zoom PERCENT] [--moving-pan] [--control slider\|curve\|wheel] [--action ID --parameter NAME] [--crop DEGREES] [--basic] [--presence] [--curve-layer] [--detail] [--lens] [--perspective] [--mask] [--masks N] [--mask-presence] [--mask-overlay] [--reference-renderer] [--window WIDTHxHEIGHT] [--idle] [--warm MS] [--contend N] [--usage off\|fast\|slow\|offline]` |
| Verify golden fixtures; generate 24 MP, 60 MP, the mixer and presence scenarios' own hue-wheel and gradient/edge/texture/flat workloads, the `mask-range` scenario's own colour-chart patches and the `curve` scenario's grey ramp and colour patches, the `grain` scenario's mid-grey field with its band of black, white and colour patches and the `compare-zone-plate` scenario's 6000 × 4000 zone plate | `cargo xtask fixtures`, `cargo xtask generate-fixtures [--output NEW_DIR]` |
| Catalog test data, deterministic from the seed (default 1), from one shoot plan (trips across six bodies, with and without GPS, a same-day jump of over 25 km, bursts, brackets with and without exposure bias and with no metadata step, undated files; bodies that write no time offset keep UTC). `--images N` (93 to 5,000): N real 640 × 427 JPEGs with full EXIF and a 160 × 107 embedded thumbnail, laid out as a camera card (`images/card/DCIM/100NZ8_1/`, `100NZ8_2/`), card dumps (`images/Card dumps/<date>/`), user-named folders (`images/2026-09-14 Lake/`, `images/From Anna/`) and `images/iPhone export/`, with their ground truth in `images/manifest.json`. `--files N` (at least 93): a current-format `catalog.sqlite` and its index `catalog.index/index.sqlite` of N files with no image files, on a fictional disk (a mounted `NIKON Z 8` card, `/Users/generated/Pictures` and the unconnected `Photos SSD`), some picked and some developed already. `--assets M`: M developed photographs in `catalog.sqlite` (those developed from the files, then older trips over several years), with catalog folders, collections, a smart collection, and removed, offline, missing and changed originals; a million takes under a minute in a release build | `cargo xtask generate-catalog --output NEW_DIR [--files N] [--assets M] [--images N] [--seed N]` |
| Adding a camera: download selected CC0 samples from the raw.pixls.us index, verify their SHA-256 and read each with the RAW adapter, or see why it refuses them | `cargo xtask raw-camera-metadata --index FILE --ids ID[,ID...] --output NEW_DIR [--max-source-mib N]` |
| Regenerating the bundled gazetteer from a downloaded GeoNames `cities15000.txt`, offline ([dependencies](dependencies.md#bundled-place-names)) | `cargo xtask gazetteer --source FILE --output NEW_FILE` |
| Fetch the four pinned ONNX Runtime archives and verify pyke's published build attestation for each; needs network and an authenticated `gh` ([ONNX Runtime](#onnx-runtime)) | `cargo xtask onnxruntime-attestation --output NEW_DIR` |
| Adding a camera: a DNG or TIFF's IFDs, geometry and calibration tags and opcode-list layouts, read-only | `cargo xtask inspect-dng --source DNG [--json NEW_FILE]` |
| Authentic RAW editor journey and reopen over one file the RAW manifest lists | `cargo xtask smoke --scenario raw-editor --source RAW --manifest FILE --output NEW_DIR [--binary PATH]` |
| Rebuild the pinned offline Lensfun resource | `cargo xtask lensfun-import --source UPSTREAM_DIR --output NEW_DIR` |
| Lens selection/export and marked-edge qualification through the JSON API | `cargo xtask lens-qualification --manifest FILE --edges FILE --output NEW_DIR` |
| Rendered Lens correction and Perspective workflow | `cargo xtask smoke --scenario lens-perspective --output NEW_DIR` |
| Native macOS visibility gate and three 30-second external CPU windows each with Performance expanded, collapsed and window hidden, over the generated 24 MP photo; transparent background-only window, no activation | `cargo run --release --locked --package xtask -- smoke --scenario visibility-monitoring --output NEW_DIR` |
| A commit while the window is natively minimized and another while it is hidden, each followed by `analysis.request`: the GPU's counts adopted for the new entry under the native fact, the answer a ready report of that entry within the histogram tolerance; macOS only | `cargo xtask smoke --scenario hidden-analysis --output NEW_DIR` |
| Rendered smoke scenario, needs a native graphical session | `cargo xtask smoke --scenario NAME --output NEW_DIR [--binary PATH]` |
| Every smoke scenario, with its launches and frame counts, what it opens and its window | `cargo xtask smoke --list` |
| A recorded smoke run's checks again, over a copy and without launching | `cargo xtask smoke --verify-only RUN_DIR --output NEW_DIR [--scenario NAME] [--source RAW]` |
| Rendered crop workflow and overlay | `cargo xtask smoke --scenario crop --output NEW_DIR`, `--scenario crop-draft` |
| Rendered Corrections workspace: every gesture and key, live and committed Clone pixels, stacking read from pixels, the no-source notice, history preview, JPEG export, Select Remove/Put back after reopen, the limit refusal, the overlay held to the core's `render.transform` and the capture with the pins hidden through a crop, a straighten and a Perspective warp, and Locate of an original moved while the editor was not running, in eight background launches | `cargo xtask smoke --scenario corrections --output NEW_DIR` |
| Rendered Corrections on a supplied RAW: automatic Heal spots and a set-source Clone stroke whose destination reads its source, `/`, undo, redo, a version, a history preview, Restore and its undo, reopen, Select's preview, Remove and Put back, the overlay through the lens profile and a Perspective warp held to `render.transform`, the GPU's exports held to the reference export by the spatial limit, `export.plan`, `batch.export` and `export.write` in the run's own owner (no GPU) read with `job.read` and compared, and Locate of a copy of the RAW moved while the editor was not running, in six background launches | `cargo xtask smoke --scenario raw-corrections --source RAW --output NEW_DIR [--binary PATH]` |
| Rendered image information: key and palette toggles, capture fields, selected/history/live crop dimensions, zoom and hidden panels, without photo uploads | `cargo xtask smoke --scenario information --output NEW_DIR` |
| Rendered workspace panels, mode, preview, the combined crop section’s transform icon row, an agent's conflicting commit and palette; unavailable-provider notice | `cargo xtask smoke --scenario workspace --output NEW_DIR`, `--scenario unavailable` |
| Rendered Auto tone: query/button/shortcut/preset parity, all eight displayed fields, repeat, undo, history and Compare refusal, and the palette entry with its declared chord; an optional source substitutes a RAW | `cargo xtask smoke --scenario auto-tone --output NEW_DIR [--source RAW]` |
| Auto tone local Lightroom fitting, with explicit consent for each invocation; figures only, no automatic adoption | `cargo xtask auto-tone-fit --manifest FILE --output NEW_FILE --consent-owner-photos [--rounds 1..6]`; [manifest and interpretation](../design/auto-tone.md#tuning-against-lightrooms-auto) |
| Auto tone engine distributions on prepared 24 MP and 60 MP JPEGs, native GPU and reference, cold/warm sample cache, 30 samples each; excludes source preparation, commit and preview | `LUXFORGE_GENERATED_FIXTURES=fixtures/generated LUXFORGE_AUTO_TONE_OUTPUT=NEW_FILE cargo test --release -p luxforge-app auto_tone_measure_photo_sized_inputs -- --ignored --nocapture` |
| Rendered Basic slider gesture: draft, commit, typed value, undo, reset and an agent's conflicting commit | `cargo xtask smoke --scenario basic --output NEW_DIR` |
| Rendered Basic panel on a JPEG: all three groups, the White balance group's four controls (Temperature, Tint, Neutral picker, As shot) with As shot sending Basic's own 0 and 0, historical values, a group reset, the neutral picker, As shot after a warm drag, and the default screen with Basic expanded and every other section collapsed | `cargo xtask smoke --scenario basic-panel --output NEW_DIR` |
| Rendered histogram, clipping overlays, a `render.sample` of the edited pixel and a drafted frame, each report held to an independent reduction — the reference's exactly, the GPU's (the Original undone to and an exposure released on the GPU) its clipping counters within 0.1% of the output pixels and `analysis.request`'s bins within a quarter of a code by the earth mover's distance — a GPU drag's counts marked updating, and `analysis.request` a ready hit on the GPU's report | `cargo xtask smoke --scenario histogram --output NEW_DIR` |
| Rendered Basic composed with crop and straighten | `cargo xtask smoke --scenario basic-crop --output NEW_DIR` |
| Rendered restart: a Basic edit committed in one launch and reopened in the next | `cargo xtask smoke --scenario basic-restart --output NEW_DIR` |
| Rendered Presence: section expand, a Clarity drag and cancel, Texture and Clarity each committed at Fit and 100%, Dehaze at both signs, all three fields at once through the raw API and the module reset, over a generated gradient/edge/texture/flat fixture | `cargo xtask smoke --scenario presence --output NEW_DIR` |
| Rendered Colour mixer: section expand, a Red hue drag and commit at Fit and 100%, a Saturation group reset, a stronger hue shift and the HSL tab's Saturation and Luminance views, over a generated hue wheel | `cargo xtask smoke --scenario mixer --output NEW_DIR` |
| Rendered colour grading: the Grading tab, a Shadows wheel drag held and released as one entry, a typed luminance, a drag through the centre keeping the hue, the Global view and back with no frame or entry, another client's Global tint and Reset Grading keeping an HSL edit, over the generated hue wheel | `cargo xtask smoke --scenario grading --output NEW_DIR` |
| Colour grading alignment slice: a Lightroom round of XMP-carrying variants, Luxforge's own renders of it for the self-test, and the measured, fitted responses against the owner's uncompressed TIFF exports ([colour grading](../design/colour-grading.md#final-reference-analysis-and-lightroom-refinement)) | `cargo xtask grade-align generate --output NEW_DIR`, `grade-align render --round DIR --output NEW_DIR`, `grade-align measure --round DIR --output NEW_DIR [--lightroom DIR]` |
| Lightroom alignment round: synthetic targets, XMP-carrying variants with optional corpus RAW copies and sidecars, a manifest and the owner's import and export instructions ([Lightroom alignment](../design/lightroom-alignment.md)) | `cargo xtask lr-align generate --round 1\|2 --output NEW_DIR [--corpus CACHE] [--manifest RAW_MANIFEST] [--families ID,...]` |
| Lightroom alignment measurement: the round's variants through the CPU reference renderer's study-only 16-bit output (a round's RAW photographs developed by the editor service in a scratch catalog under the output) against the owner's 16-bit TIFF exports, each setting's response, monotone map, residual and contact sheet, the ranked summary with level C candidates, the exports' own metadata and the base rendering ([measuring a round](../design/lightroom-alignment.md#measuring-a-round)) | `cargo xtask lr-align measure --round N (--folder ROUND_DIR \| --exports DIR) --output NEW_DIR [--families ID,...]` |
| Lightroom alignment fold: each Basic field's measured families from `measure` outputs fitted jointly into the slider responses Basic freezes, as `response.json` with `fold.json` and `fold.md` ([Basic realigned](../design/lightroom-alignment.md#basic-realigned)) | `cargo xtask lr-align fold --measured DIR [--measured DIR ...] --output NEW_DIR` |
| Rendered Tone curve over a generated grey ramp and the orientation fixture's four colours: section expand, three on-diagonal points through the API (identity bytes), a point drag held and released, a point added and one removed, the Points list opened, a fourth point added and an S-curve typed one coordinate per Enter, the module reset from the band, and a radial mask with the curve dragged through it (scope chip); against the neutral frame, no new decrease along the ramp rows, channel spread within one code, each unclipped patch's Oklab hue kept within 1°, the S-curve lowering the ramp's lower half and raising its upper half, and an identity curve drawing the neutral pixels exactly | `cargo xtask smoke --scenario curve --output NEW_DIR` |
| Rendered Vignette: section expand, an Amount drag and commit at Fit and 100%, roundness and feather extremes, a post-crop recentre and the module reset | `cargo xtask smoke --scenario vignette --output NEW_DIR` |
| Rendered Grain: the section hidden and offered again as another client turns the `grain` flag off and on, its expand, an Amount drag and commit at Fit, Size and Roughness at 100%, a 1:1 crop, undo and redo, judged at 100% | `cargo xtask smoke --scenario grain --output NEW_DIR` |
| Rendered Before/After at Fit over the generated 24 MP zone plate, launched with `--no-gpu-render` so the reference renderer draws the photograph and After from the exact raster in every run (where the GPU draws the picture at rest, After at Fit is its picture at the view's size): After's retained exact raster drawn below its size, judged by the zone-plate statistics (the standard deviation and mean of its luma beyond the display's Nyquist limit against an independent linear-light box reduction, so full-contrast replica rings fail it) with its mip levels in the resident photo-slot bytes; the photograph at Fit before the comparison, drawn at the display size with no mip level, is the control, and no mip level stays resident once the comparison ends | `cargo xtask smoke --scenario compare-zone-plate --output NEW_DIR` |
| Rendered Before/After at Fit over the generated 60 MP JPEG, whose exact raster the device's textures hold in tiles and cannot give mip levels: After alone must equal the display-size photograph drawn before the comparison, with no mip level resident | `cargo xtask smoke --scenario compare-tiled --output NEW_DIR` |
| Rendered GPU preview stage at Fit: the orientation fixture drawn through the photo surface's GPU stage with the identity program, launched with the `--evidence-gpu-identity` test hook; `load`'s fixture, placement and readiness checks over the GPU-drawn frame, which must record the `gpu` drawing path, no fallback, the boundary of the frame on screen with the CPU frame not drawn, at least one pass, GPU-preview figures within the 2 GiB budget and the status bar's `GPU preview · N ms` with that frame's own figure | `cargo xtask smoke --scenario gpu-identity --output NEW_DIR` |
| Rendered GPU preview gestures at Fit over the orientation fixture: a Basic drag whose first tick holds the frame on screen while the surface evaluates the one boundary and whose later ticks are drawn on the GPU with no preview job, each GPU frame's boundary, draft revision, budget figures and `GPU preview · N ms` label checked against its state and its pixels against the frame its release commits, then the boundary kept on the GPU as the resident one once settled, within the budget; a Detail drag drawn from that resident boundary from its first tick, asking for none, its pixels against the frame its release commits; in Mask mode under the coverage tint, a linear gradient's resting middle handle pressed and moved twice on the GPU without letting go, with the overlay following it, its pixels against the frame its release commits, and a brush stroke painted a position per tick, its positions on the GPU; for the settle, each commit replacing a GPU frame dissolving from that frame's revision and boundary, the drag's GPU frame against its settled frame within the pointwise limits, an `idle` step after the dissolves drawing nothing of its own (an idle step's settle lasts while the GPU stage still compiles, at most a minute more, since a warm-up's end wakes the editor), a drag with both clipping overlays drawn on the GPU with its own marks, and a release's dissolve cancelled by a clipping toggle and by the next gesture where it still runs when they take effect, one that ended first recorded with both times; then in the pointer mode, over a committed Dehaze and Clarity, a Texture drag, a Clarity drag and a Basic drag under Presence, each a tick a step, each begun once a `gpu_warmed` step has seen the committed stack's warm list compile (at most 60 s after the commit's quiet; a drag that begins with anything still compiling fails) and no frame of it waiting for a compile, every GPU tick drawn with no preview job, its compute passes counted from `gpu_preview_spatial_passes` (at most five for a tick that moves only Texture's or Clarity's gain), its plan's lights named — the Presence drags' the stand-in with the Detail committed earlier left out (`stand-in`), the Basic drag's computed every tick from the source (`source`) — and its pixels against the frame its release commits, and the launch's first warm-up recorded once it ended, with its figures (`gpu_warm_up`, `first`) | `cargo xtask smoke --scenario gpu-preview --output NEW_DIR` |
| Rendered GPU preview drags at percentage zooms over the orientation fixture: the Basic drag at 100%, its boundary held for the visible region from one request and its later ticks on the GPU with no preview job of any kind, and at 200%, where the whole photograph is still in view, drawn from that boundary, kept resident, from its first tick, each GPU frame's boundary, draft revision, budget figures and label checked against its state and its pixels against the frame its release commits, at 100% over a committed Dehaze and Clarity a Texture and a Clarity drag on the GPU, their compute passes counted (at most five a tick), and a Basic drag under that Presence on the GPU too, its light computed every tick, each naming its lights `source`; with Detail committed under Presence and Dehaze, a Texture drag and a Detail drag on the GPU, their light the stand-in with Detail left out (`stand-in`), each of these 100% drags held after its first tick until the sequence its region plan asked for has compiled (a `gpu_warmed` step, at least 4 s and at most 60 s), since a percentage view's plans are not warmed; and at 800% panned past its region as it ticks, the old boundary let go, the new region's asked for and every GPU frame's region holding the view recorded with it; each Basic release's committed frame dissolving in from the drag's GPU frame, its identities checked and the capture recorded as during or after it; then back at 100%, the whole stage in view and a drag there on the GPU; and, in a second short launch, Basic drags at 50% and then 33%, where the view draws the displayed-size reduced stage of the whole photograph: each drag's boundary held for that stage from one request (its bounds the view's), its later ticks on the GPU from a whole frame's plan with no preview job and nothing said in the status bar, each GPU frame's boundary, draft revision, budget figures and label checked against its state, the same settings drawn twice to the same bytes, its pixels against the frame its release commits and within the pointwise limits of the settled frame, the release's committed frame dissolving in from the last GPU frame, and the boundary kept resident | `cargo xtask smoke --scenario gpu-preview-zoom --output NEW_DIR` |
| Rendered percentage zooms: 50%, 100%, 120%, 800% and 1600%, pans to the centre and the far corner at 1600%, and idle checks at Fit, 100% and 1600%, over the generated 24 MP and 60 MP JPEGs, one launch each | `cargo xtask smoke --scenario zoom --output NEW_DIR` |
| Rendered high-zoom minimap over any photograph (the generated 24 MP JPEG by default, `--source` for the 60 MP one or a supplied RAW), in two launches: `gpu` across the threshold inclusive at 200% and fractional either side through `view.set` and a pinch, 800%, a rectangle drag into each corner and a click, hidden panels, a collapsed filmstrip, a smaller window and the interface at 125%, an edit, History, a straightened crop, a mask and the mask mode, the window hidden and shown, a photograph that fits both axes and back, Select and Develop again over the photograph opened second, and Fit; `reference`, with `--no-gpu-render`, through navigation, edits, a crop, a mask and a resize. Every frame holds the card's placement, the session pan and the overview's version and stage to independently worked geometry ([minimap](../design/minimap.md)) | `cargo xtask smoke --scenario minimap [--source PHOTO] --output NEW_DIR` |
| Rendered 100% viewport with two masks and a rotated crop: draft, pan, release, settled reuse, history and overlay identity; GPU draw counters must record no blank or stale photo. The first draft is drawn on the GPU's region or by the reference's whole frames; over the GPU's region its capture carries the mask's coverage of that region and the plan's own clipping marks, and its histogram is updating or the reference frame's report of its own revision | `cargo xtask smoke --scenario viewport-region --output NEW_DIR` |
| Rendered ordinary 100% to Fit refit after 1 s of quiet: disable evidence ticks and frame capture before changing view, check requested GPU draw identity and blank count at the deadline before capture resumes, then capture the resulting frame | `cargo xtask smoke --scenario viewport-idle-fit --output NEW_DIR` |
| Rendered copy/paste settings over the `filmstrip` scenario's catalog folder, pressed in Select and opened with `D`: keyboard copy, chooser, paste and undo, Paste from previous, filmstrip and Select batch confirmation and reports; a RAW source covers white-balance skips across kinds | `cargo xtask smoke --scenario copy-settings --output NEW_DIR [--source RAW]` |
| Rendered Presets: section expand, an XMP and a Luxforge preset imported, each applied from its row, undo, the create form filled and submitted, a native preset applied to the Original, `preset.list` through the `api` step and a delete through the row menu | `cargo xtask smoke --scenario presets --output NEW_DIR` |
| Rendered export, in two runs. `menu/` over the EXIF orientation 6 fixture, brightened and cropped to 16:9: the title bar's Export menu open, the displayed entry exported with metadata stripped, again with all its metadata and once through the reference renderer, into the run's evidence directory, each result naming its renderer (the GPU, or the reference for `requested`), the GPU's stripped export decoded within the pointwise display limit of the reference export over every pixel, the two GPU exports of the edited entry (stripped and during comparison) the same bytes, the GPU tile worker's figures showing one stream per GPU export on the window's adapter, each file decoded independently for its dimensions against the captured output stage, its byte length, ICC profile, APP1 segments and EXIF orientation, and an export to the stripped file's name refused with the status bar's reason and the file unchanged. `sheet/` over the generated 24 MP and 60 MP JPEGs (`generate-fixtures`), a 16,384 × 64 JPEG the run writes as `sheet/wide.jpg`, and the RAW `--source` names, its frames pending without one: the Export sheet's Web, Print and Master written and decoded, each request the sheet's settings, Web sharpened for the screen and Print for glossy paper; a changed Web saved as a preset, changed, updated and deleted; the taken name and Export again; Web written as an 8-bit TIFF sharpened and with Sharpen None by a second launch, `pair/`, the sharpened file within the spatial display limit of the unsharpened one sharpened by the reference with no pixel's chroma changed, and Print's JPEG nearer Master's TIFF sharpened for glossy paper than Master's own; an optimised WebP of the wide JPEG refused (`webp-too-large`), the 60 MP JPEG's optimised WebP and JPEG warned (`large-image`), the JPEG exported with its progress bar from the start, rising, opened into the Performance section and cancelled there, leaving no file; a batch of every photograph from Select with the wide one left out, said before and reported after, and the 60 MP one's WebP written; plans asked only for the settings they depend on, at most two for three changes at once, and no sheet gesture asking for an asset's state, history, a preview or an upload | `cargo xtask smoke --scenario export [--source RAW] --output NEW_DIR` |
| Rendered Performance section: open and sampling from the launch, a filled window, a straighten, Detail and a commit of all three Presence fields, the stack's reference export listed as long work while it runs and then as finished, collapsed and asleep, then reopened on a fresh window, over the generated 60 MP JPEG, with the editor's memory read by the runner from outside the process and held to the section's figures on idle frames; `--source RAW` runs the same over a RAW photograph, outside `rendered` | `cargo xtask smoke --scenario performance --output NEW_DIR [--source RAW]` |
| Rendered Basic section over a supplied RAW file, in place of a RAW section, which no frame lists: the White balance group's four controls in the JPEG's order, each the RAW development's (Temperature in K and Tint over `set-raw`, the Neutral picker entering the sensor pick, As shot sending `set-raw {white-balance: as-shot}`); a Temperature drag left open and then released, at Fit and at 100%: its first tick planned for the GPU and held only for a reason that passes, its drafted frame drawn on the GPU with no preview job (at Fit over the source reduced to the view, at 100% over the visible region cut from the source) and differing from the frame before it, its histogram marked updating with no report adopted for a drafted frame, and its release landing the exact committed development, drawn at rest with its own report; the moving GPU frame is reported against the release's picture at rest over the photograph on screen by the pointwise statistics and not gated, failing only on a gross error, a worst 16 × 16 block past 10 ΔE00, with the share of the scene's Bayer sites at 0.99 of sensor white or above under the drags' gains recorded beside it as context; each drag keeping the tint in force (the first, from As shot, the core's as-shot tint) in the committed payload and in the Tint field throughout; then a double-click on Temperature, Tint and Exposure: the first press's committed jump and the reset that follows it, each checked as two entries with the reset sent against the jump's revision and never refused — Temperature and Tint back to As shot (`set-raw {white-balance: as-shot}`, the entry labelled Reset White balance, both fields showing the core's as-shot equivalent, checked back through the forward map), Exposure back to 0 EV; Basic's dot, absent on the untouched photograph, present after the committed custom temperature and absent again at As shot and 0 EV; `W` entering the RAW development's sensor pick with Basic's Neutral picker selected, and Escape leaving it; then a crop drafted on the RAW's whole input stage, 16:9 and straightened by 7°, whose draft is one picture (an 80 × 60 grid of stage points is compared with the unstraightened draft at the same points; of the at least 1,200 whose scene is 8 codes or more from the canvas colour there, after the draft's dimming outside the crop rectangle, under 0.5% may show the canvas, so dark scene content the canvas's colour is never taken for a gap; `STRAIGHTENED_RECORDED=DIR cargo test -p xtask straightened_drafts_recorded -- --ignored` judges the straightened draft of each recorded `DIR/raw-panel*` run this way, whatever an earlier check found), applied at Fit, read at 100% through two `render.sample` calls and replaced by a −12° 3:2 `edit.crop-fit` at 100%: no step logs a failure, every committed frame shows the current entry at the output its payload declares, placed and centred at Fit within 4 px, and each sample's codes are the canvas's own at that stage pixel within one code; not in `rendered`, because no RAW photograph is checked in | `cargo xtask smoke --scenario raw-panel --source RAW --output NEW_DIR` |
| Rendered Look section over a supplied RAW file: the Original's Standard look, the section directly above Basic, Neutral and Standard from the section (Neutral darker and flatter, Standard back to the opened picture), an Amount drag drafted on the GPU and released, the module reset, a double-click on Amount, `edit.set-look` through the API and the Settings row; the Look band's edited dot dark only at Standard 100 | `cargo xtask smoke --scenario look --source RAW --output NEW_DIR` |
| Rendered module capabilities: settings, a profile, its key, a download grant and install through `api` steps, the photo-data consent denied then allowed, a task with progress, Apply and a refused task through the desktop, against a loopback proof endpoint | `cargo xtask smoke --scenario capabilities --output NEW_DIR` |
| The real desktop against the local usage statistics reference stack: builds the release editor, starts a throwaway Docker stack, runs the `usage-backend` scenario (three background launches, each test receiver a relay to the stack's ingress) and checks what the stack stored and logged, then removes the stack ([the backend journey](../design/usage-statistics.md#the-backend-journey)); needs Docker, outside every `verify` tier | `services/usage-statistics/test.sh --client NEW_DIR` |
| Desktop against the hosted Cloudflare test tenant through the backend repo's `npm run relay`; expects acceptance within 10 batches/minute, checks only the client/HTTP side ([commands and scope](../../services/usage-statistics/DEPLOYMENT.md#the-desktop-against-the-live-test-tenant)); outside `verify` | `LUXFORGE_USAGE_INGRESS=http://127.0.0.1:8788 LUXFORGE_USAGE_BACKEND_PROFILE=live cargo xtask smoke --scenario usage-backend --output NEW_DIR` |
| Rendered usage statistics end to end over three background launches sharing one isolated configuration and a loopback receiver: the notice once and declined, an opt-in through Privacy, GUI and `luxforge-ctl` operations in one batch in the order performed, and an opt-out through the live session cancelling a held upload ([the background journey](../design/usage-statistics.md#the-background-journey)); needs the release editor and `luxforge-ctl` | `cargo xtask smoke --scenario usage --output NEW_DIR` |
| Rendered UI themes at 1440 × 900: the synthetic Omarchy set (`fixtures/themes/omarchy`) imported through the Appearance tab's Import Omarchy theme… with each theme's outcome listed, a folder imported again listed as already imported; Luxforge Dark, the bundled Nord and both imports drawn, the panels, title bar, a control and the canvas sampled against each frame's recorded tokens, the surround within 0.010 OKLCh chroma, the photograph's pixels and an export's SHA-256 the same under every theme, the Grey canvas kept under a light theme, and a second client switching back with `preferences.set` | `cargo xtask smoke --scenario theme --output NEW_DIR` |
| Rendered Settings › Agents in two launches: the tab opened from the palette with no agent connected, Codex's configuration chosen and copied and Claude Code's shown, each as the core writes it, a real `luxforge-mcp` started beside the editor and attached as Claude Code, listed with its `session.clients` row and disconnected through the tab; then the editor alone in a folder of its own, saying which `luxforge-mcp` it looked for and how to build it | `cargo xtask smoke --scenario settings-agents --output NEW_DIR` |
| Rendered module layout at 1440 × 900: a second client turns the `modules.manager` flag on, then a band's menu moves Vignette to the top of the panel and turns it off (the footer names it), the photograph with a Vignette layer reopened draws its Off · edit kept band, expanded with its values and Enable, Customize panel… opens Settings › Modules at Vignette, the Tools group moves Crop ahead of Corrections, the strip's ⋯ menu lists them, Customize tools… opens the Tools group and Reset all restores everything; each `modules` step's frame records the owner's `module.layout.read` and `module.list`, which the layout drawn must equal, and each photograph's on-screen pixels hash the same in every frame showing it unobstructed | `cargo xtask smoke --scenario module-layout --output NEW_DIR` |
| Rendered external module over four background launches at 1440 × 900 sharing one data root, configuration and catalog, from an empty data root: the `modules.manager` flag turned on by a second client in the first launch, the Split toning example built with `module-package`, inspected and installed through the review sheet and Relaunch; after relaunch its Community band, `module.list`, `schema.list`, a slider and `edit.set-split-toning` edit, the program probed (`{"probed": M}`) and drawn in the Modules tab, the GPU export within the colour class of the reference export, a preset and a copy-settings paste carrying it, a typed `luxforge-mcp` client's `edit_set-split-toning` call, the module off with the export unchanged, Uninstall…; then Not installed with the layer kept and the export refused, reinstall, and exports byte for byte the second launch's; the originals unchanged; writes `external-module-checks.json`; needs the release editor and `luxforge-mcp` beside it | `cargo xtask smoke --scenario external-module --output NEW_DIR` |
| Package and check an external adjustment module ([authoring](module-authoring.md)): `module-package` builds the crate for `wasm32-unknown-unknown` (the target `rust-toolchain.toml` installs) into `target/modules` and writes a reproducible `.lfmodule`; `module-check` reads it with the core's reader, loads it on the module engine, runs the reference and probes the program on the local adapter, reporting without gating | `cargo xtask module-package DIR --output FILE`; `cargo xtask module-check FILE [--json NEW_FILE]` |
| Rendered MCP journey: the hidden desktop over a synthetic RAW and the generated 24 MP JPEG, driven by two `luxforge-mcp` clients (2026-07-28 compact as Claude Code, 2025-11-25 typed as Codex): tools listed, both photographs read, an edit each with its history actor and the changed frame, the large preview attached at 2048 px, Settings › Agents listing them, Disconnect during a held call (`connection-lost`, then `session-replaced`), both edits undone in the desktop and the originals unchanged; every message checked against its era's vendored schema; needs the release editor and `luxforge-mcp` beside it | `cargo xtask smoke --scenario mcp --output NEW_DIR` |
| Rendered Masks panel over the photograph the design boards use: Sky, Face (a radial, a subtracting brush of two strokes and an intersecting luminance range) and Foreground built through the panel and renamed through `mask.rename` and `mask.rename-component`, Foreground's overlay hidden with its eye, Face's amount, Exposure and Clarity through it; then the Brush section armed and put down, a held stroke's draft bar, the New mask menu and Escape, Radial 1's fields, the overlay in each mode and both tints, a hovered row, and Radial 1 selected with its handles resting and no draft, then its rotation grip swung to −12° and committed as one entry on release, the mask-mode board's own state. Every frame's list, open mask, selected component, overlay and mode are checked against the plan, and the draft bar, scope chips, dot and bound layers by state | `cargo xtask smoke --scenario mask-panel --output NEW_DIR` |
| Native masking interaction regressions: unplaced creation, selected/armed targets, live and committed brush flow/feather, deliberate hiding and analytic live-gradient coverage under rotated crop at Fit/100% | `cargo xtask smoke --scenario mask-interactions --output NEW_DIR` |
| Range selections picked on a real photograph: each pick a new unbound range mask from New mask with the eyedropper armed, the pick sent through `mask.pick-<kind>` as a click and as a drag, the same rectangle asked of `mask.sample-input-area` (which names the renderer that read it) and the mask's coverage drawn on black. Picks are declared per corpus photograph, aimed at its skies, skin, foliage and neutrals; another photograph gets a whole-frame luminance drag and a centre colour click; what a photograph does not hold is reported unavailable. It judges no selection's quality ([range masks](../design/range-masks.md)) | `cargo xtask smoke --scenario range-corpus --source PHOTO --output NEW_DIR` |
| Rendered Select workspace over a catalog and folder of images the run generates (`generate-catalog --files 2000 --assets 3000 --images 120`, seed 1; the generated index has no image data behind it, so its cells are placeholders): `G`, with the sources panel's cards, volumes and catalog counts checked against `card.list`, `volume.list` and `catalog.info`; an event opened from the sources panel with its grid grouped by day, camera and moment, the first cell made active and the selection extended with the arrow keys, the Group chip set to Day, an agent's `pick.set` through a second client read again through the event sync; Day › Camera › Moment again, each day heading and moment header counting the picks the layout counts; a single file clicked and picked with `P`, a bracket picked with its header's Pick all, `Cmd+Z` undoing Pick all, then the desktop's pick, then finding nothing of the desktop's to undo while the agent's pick stays, and `Shift+Cmd+Z` redoing the pick, each request checked against what an agent writes with the desktop's actor; a first look at a generated folder of 48,000 files captured with its progress sheet, Continue in background with the job in the status bar and the Performance section, and the job cancelled from its row; the folder of real JPEGs browsed on disk (read by the index lane, then viewed); a scratch folder of six of those JPEGs (`add-folder/`, copied into the run's output) added with Add a folder…, bypassing only the dialog (`index.add-folder` as an agent writes it, its listing followed to its end, the folder then listed under On disk with its six files beside the generated catalog's offline indexed folders, every row as the owner's `index.folders` lists it) and the add undone with `Cmd+Z`, the folder gone from the list and from `index.folders` after the run; then the catalog, after the run develops 28 of the generated JPEGs into the catalog folder `Real photographs` through its own client (`folder.create`, `index.refresh`, `pick.set`, `pick.plan`, `pick.develop`) and makes the library preset `Warm` (`preset.create`: Basic's exposure and a RAW development no JPEG takes): the folder viewed from the sources panel with its photographs' rendered previews, the Metadata browser opened with the core's `browse.facets` counts, a camera chosen in it and a search typed (each changing only its part of the query, the camera's view the size its facet counted), the view saved as a smart collection (`collection.create-smart` with exactly the query shown, read back from `collection.list` after the run) and the smart collection viewed, a photograph clicked and moved to Bodensee (`asset.move` of the selection), five selected and added to Print order from the Info panel (`collection.add`) and the add undone with `Cmd+Z`, and the folder renamed and nested in Travel from its menu (`folder.rename`, `folder.move`); five selected again, `Warm` applied from the Develop band's Apply preset… (`batch.apply-settings` of the selection with its `preset_id`, its report — five done, each without the RAW development — the `result` of the job's own `job.read` record, the view read again with the five edited) and its report opened from the status bar, and the five exported from the Export sheet Export 5… opens in batch mode, Choose… answered with the run's empty `batch-export/` folder (`batch.export` with the sheet's settings, the files on disk exactly those its report wrote); an edited photograph clicked, its Info panel's Send back greyed with a reason that is, word for word, the core's own refusal of each edited photograph's `asset.send-back` asked after the run, and an unedited one right-clicked (selected alone, its menu offering Send back and Remove from catalog…) and sent back from the menu (`asset.send-back` of the selection, the folder's view and All photographs one smaller, the file picked again by the desktop in the catalog left behind); one photograph removed from its Info panel after the confirmation (`asset.remove` of the selection) and the removal undone with `Cmd+Z`, two removed with ⌫ after the confirmation, Removed viewed, one put back (`asset.restore`) and Removed emptied after its confirmation (`catalog.empty-removed`, deleting every removed photograph, the generated ones included), the Removed and All photographs counts at each step those `catalog.info` answered; each request checked against what an agent writes and the catalog left behind read again (one `Preset: Warm` entry in each preset photograph's `history.list`, Removed empty, two photographs fewer); and the Develop tab opening Develop on `Real photographs`, the catalog folder viewed last and renamed and nested in Travel since, with its photographs in the filmstrip and Select's view as it was; each frame's `select` block checked against the core's own `browse.view` answers and the owner's `session.state` for the desktop, the folder's moments against its manifest, and the catalog left behind read again for both clients' picks and the journal of their changes | `cargo xtask smoke --scenario select --output NEW_DIR` |
| Rendered Missing originals over originals the run makes and reorganizes (real JPEGs from `generate-catalog --images 120`, seed 1, developed with `pick.develop` from a disk image labelled Photos SSD, a second image, Old SSD, and a scratch card-dump folder; on macOS the images are made with `hdiutil` and attached with `-nobrowse` inside the run, elsewhere scratch folders stand in for them): within Photos SSD one folder moves to `Archive/` with five files as they were, one rewritten, one duplicated and one deleted (its copy kept outside the archive), another goes deep into 20,000 scratch folders, the card dump is deleted and Old SSD detached, and `source.check` records them missing; then `G`, Missing originals from the sources panel, Find in a folder… on the moved folder, the Needs you and All filters, Choose… of the second identical copy, a row selected, Find in a folder… on the deep folder stopped while it walks, Relink, and Locate… of the deleted photograph's copy. Each frame's `missing` block is checked against the core's own `source.missing` and `source.find` answers taken before the launch (`resolve-missing-expected.json`), and the catalog the editor left is read again (`resolve-missing-after.json`): the six verified pairs and the located photograph point at their new files, every other photograph is where it was, and the journal holds exactly the relink and the Locate | `cargo xtask smoke --scenario resolve-missing --output NEW_DIR` |
| Rendered Select loupe over a folder of 120 images the run generates (`generate-catalog --images 120 --assets 1`, seed 1): the folder browsed, a burst's first frame clicked and opened with `E`, `→` twice, `1`, `↓` and `↑` across the moments either side, `Esc`, a bracket from metadata opened and stepped, `Z` (the 100% region at the frame's middle), `C` (the bracket side by side) and `P` picking the bracket's frame where it stands, `Esc`, then the burst's second frame opened and picked with `P`, which moves on to the next moment's first frame; `Esc`, All photographs, an imported photograph opened in the loupe, `D` asking for a catalog folder with the loupe kept, and the photograph opened in Develop as a double-click opens it, its own catalog folder in the filmstrip; each frame's `select.loupe` block checked against the core's own rows (the active frame's name, the picture its own frame's full loupe tier in every frame, settled, within the decoded budget), the drawn picture's middle and the inset's region read from the capture against the files decoded independently, each bracket frame nearer its own exposure than its siblings', and each `P` one `pick.set` of the active frame's file with the desktop's actor, the view's pick count one higher | `cargo xtask smoke --scenario loupe --output NEW_DIR` |
| Rendered developing picks from a camera card (real JPEGs from `generate-catalog --images 120`, seed 1; the generated card's first Nikon Z 8 folder copied onto a disk image labelled NIKON Z 8, made with `hdiutil` and attached inside the run with `-noautoopen` as a volume a person browses, which Luxforge knows as removable as it does a card (`-nobrowse` would leave it part of the volume it is mounted in), elsewhere a scratch folder; a new catalog with a catalog folder, Portfolio picks, and an indexed folder holding copies of two of the card's first three files): `G`, the card's `DCIM` browsed, its first two files picked with `P`, the third clicked and picked with `P`, then Develop N's confirmation opened, Or add to an existing folder choosing Portfolio picks, a place typed over it with the year, place and day folders it makes listed beneath, Escape, Develop N again, the place typed again, Develop, the neighbours' large previews decoded, `→` and the photograph's exact render. Every confirmation is checked against the core's own `pick.plan` over a pristine copy (`develop-picks-expected.json`), the Develop's request against what an agent writes for the choice (`use_copies` and `confirm_removable`), its `job.read` record against the catalog the editor left (`develop-picks-after.json`: the two picks with copies point at them, the third at the card, all three in day folders under the place typed, itself in a year folder, no pick left, and the journal holding exactly the desktop's three picks and the Develop), Develop on the first photograph it answered with the three in the filmstrip, a folder under the place typed, the `→` frame drawing the next photograph's cached preview in the frame after the key, and each picture's middle against its file's. It sets the run's own originals folder (`generated/originals`) through `preferences.set` and checks it is stored and applied; the first Develop copies by default, checked by its copy sentence, its request (`{into, use_copies, copy_to_originals}`), the copies byte-identical in dated folders, the catalog's locators naming the copies and the card unchanged; then a fourth photograph is picked and developed with Leave them on the card, checked by its sentence, `confirm_removable` and its locator, the card's file | `cargo xtask smoke --scenario develop-picks --output NEW_DIR` |
| Rendered browsing and developing from a scripted camera connected by cable (`--evidence-devices`, evidence runs only: the scripted cameras and phones a JSON file names stand in for the platform's device port, with `sources.devices` on for that run): its Cameras and cards row and connection notice, Browse to its view with the items it does not show, Info's device folder, the loupe and 100% focus check, two picks, Develop N's camera sentence with no Leave choice, Develop copying byte for byte into the run's originals folder with the camera sent only listings, reads and thumbnails, and a disconnect leaving the view offline | `cargo xtask smoke --scenario connected-camera --output NEW_DIR` |
| Rendered Develop's filmstrip over a catalog of three generated JPEGs of distinct brightness (`generate-catalog --images 120`, seed 1) and, with `--source`, a copy of a RAW file (the source is hashed before and after; without one the RAW steps are recorded pending, never passed), developed with `pick.develop` into the catalog folder `Filmstrip`, made first with `folder.create`: `G`, `Filmstrip` pressed in the sources panel, which makes it the Develop folder, and `D` (Develop on its first photograph, the folder's photographs in the filmstrip, captured oldest first), then for each next photograph the look-ahead decoded, `→` captured in the frame after the key, and its exact render; `←`, a press on the first cell, and `Cmd+Option+F` twice. Each frame's filmstrip (its folder and path), active photograph, preview identity (asset and entry, drawn) and open photograph are checked against the core's view of the folder with its subfolders (`filmstrip-expected.json`), and each picture's middle against the photograph's own large preview read from the cache after the run (`filmstrip-after.json`) and nearer it than any other's | `cargo xtask smoke --scenario filmstrip --output NEW_DIR [--source RAW]` |
| Rendered HDR merge over two synthetic RAW brackets the run writes with `luxforge_testkit::hdr_bracket` (three 1536 × 1024 DNGs each at 0, −2 and +2 EV: `Brackets/Still`, seed 1, and `Brackets/Handheld`, seed 2, handheld with a moving ball; a new catalog with `Brackets` indexed, and the core's `merge.plan` of the still bracket, `hdr-merge-expected.json`). Their body is a RAW test camera outside the shipped catalog, so both launches start the editor with `LUXFORGE_TEST_CAMERAS=1`, which `result.json` records with each launch's command. The first launch: `G`, the still bracket's folder with Pick all 3 and Merge HDR in its header; Merge HDR opening the merge preview, Deghosting set to Off and the deghost overlay turned on, then Merge, captured while its pending row shows the job's progress; the merge's end, one collapsed HDR tile (`HDR · 3`) selected and active, never shown picked, in the folder `merge.plan` proposed (`merge.create` sent with the preview's `preview_id` and the plan's folder choice), with Select still shown; `S` expanding the stack, its originals at 0, −2 and +2 EV; an original picked with `P`; All photographs and the result double-clicked into Develop, titled with its catalog name, from its saved source, with its catalog folder in the filmstrip; one Exposure edit, brighter in the middle; `merge.inspect` of the open result; back to Select, `⌫` (Remove merge), `Cmd+Z`, `Shift+Cmd+Z` and `Cmd+Z`; then the handheld bracket's folder, its Merge HDR preview with the overlay on and Cancel, and Merge HDR by ⌥-click with the remembered alignment and deghosting. Every Select frame records the HDR merge jobs on `activity.list` beside the session, and is checked against them: the board lists exactly the two merges the desktop started, none after undo or redo. The catalog the first launch left is read (`hdr-merge-after-first.json`: both merges active, the edit in the result's history, two `merge.create` changes), `Brackets` is renamed, and the second launch opens the result from its catalog folder in Develop, the folder pressed by its path from the top level, its middle within 3 codes of the edited frame's and `merge.inspect` naming every input missing and the source available; the folder is named back, the catalog read again (`hdr-merge-after.json`: nothing merged again) and every original's hash checked | `cargo xtask smoke --scenario hdr-merge --output NEW_DIR` |
| Rendered display of an HDR merge at Fit and 100%: a 24 MP still bracket the run writes with `luxforge_testkit::hdr_bracket` (three frames at 0, −2 and +2 EV, seed 1, under `generated/Brackets/Still`, its body a RAW test camera, so the editor starts with `LUXFORGE_TEST_CAMERAS=1`), merged by the core into a catalog folder `Merges` (`hdr-merge-view-expected.json`); then `G`, `Merges`, the merge opened in Develop, Clarity committed through `edit.set-presence`, 100%, six pans across the photograph, a Clarity drag panned as it goes, its release and a pan at rest, Fit, and a Clarity drag at Fit. From the open on, the GPU's picture never lapses into the CPU frame or nothing (`gpu_lapsed_draws`), no draw is blank (`blank_photo_draws`), and no percentage view leaves part of what it shows uncovered (`uncovered_photo_draws`); `hdr-merge-view-checks.json` records each counter's growth by step, and the pans at 100% must have drawn the backdrop (`backdrop_draws`) | `cargo xtask smoke --scenario hdr-merge-view --output NEW_DIR` |
| Rendered panorama merges over two rows of JPEG frames the run writes from one synthetic scene (`luxforge_reference::panorama`, a level camera turned about its centre): `Frames/Row`, four 1536 × 1024 frames 30° apart with a 60° field, and `Frames/Wide`, ten 6000 × 4000 frames 26° apart with a 40° field, which stitch past 128 MP into a paged result; a new catalog with `Frames` indexed and nothing merged. The `select` launch: Select shown (where an empty catalog opens); the Row's four frames selected and the selection menu opened over them, each kind it offers planned (Merge panorama… enabled, the plan suitable); Merge panorama… opening the sheet `Merge panorama · 4 photos` (`merge.plan` then `merge.preview`, the first revision drawn with its crop and coverage and four frame outlines); Boundary Warp let go at 60 (`merge.preview-update` to the same preview, a newer revision losing no more to its crop); Frame outlines and Crop and coverage off and on again, sending nothing; Merge (`merge.create` with the preview into the plan's proposed folder), the pending row `Merging panorama · 4 photos` with its stage, then one collapsed tile (`Panorama · 4 photos`) whose Info band reads the merge's projection and field of view; `S` expanding its originals, each `Frame k of 4`; `⌫` (Remove merge), `Cmd+Z`, `Shift+Cmd+Z` and `Cmd+Z`; then the Wide's ten frames selected and Merge panorama ⌥-clicked, merging at once with Boundary Warp 60 remembered (`merge.create` with the plan), its pending row and one tile of ten with its preview drawn; every frame's `owner_merge_jobs` naming only this desktop's merges. The catalog that launch left is read (`panorama-merge-after-select.json`: both merges active, each filed where its plan proposed, two `merge.create` changes). The `develop` launch opens each result from its catalog folder: at Fit, at 100% in its bottom-right corner, at Fit again, and a linear mask with one stop of Exposure through it, lifting the covered side only; the Row's `merge.inspect`; the Wide's histogram counting the overview at Fit and a window of level 0 held at 100% (`gpu_window` in `events.jsonl`); and Develop's export of the Wide result into the launch's evidence, above 128 MP and rendered on the GPU, then its Web preset export from the Export sheet, a 2,048-pixel long edge the banded reference renders with the GPU's reason, named after the first frame with `-pano` (`panorama-merge-after-develop.json`). `Frames` is renamed, and the `offline` launch reopens both results in Develop, each covered side within 3 codes of its edited frame's, with `merge.inspect` naming every frame missing; the folder is named back, the catalog read again (`panorama-merge-after.json`: nothing merged again) and every frame's hash checked | `cargo xtask smoke --scenario panorama-merge --output NEW_DIR` |
| Auto tone's corpus agreement: for each corpus photograph this host has, as opened and under Detail, a perspective warp and a straightened crop, the values `query.auto-tone` answers through the GPU tile worker and through the reference, within 0.02 EV on Exposure and 2 units on every other field; a GPU answer naming another renderer is a gap. `LUXFORGE_AUTO_TONE_CORPUS_OUTPUT` names the new JSON file; `LUXFORGE_GENERATED_FIXTURES`, `LUXFORGE_RAW_MANIFEST` and `LUXFORGE_GPU_CORPUS_SOURCES` are read as `gpu-qualification` sets them | `cargo test --release --locked -p luxforge-app --bin luxforge -- --ignored --exact app::gpu_qualification::auto_tone::auto_tone_corpus_agreement --nocapture` |
| The capability framework's own costs (registration, capability reads, a task, artifact publish, cancellation), release only | `cargo test --release --locked -p luxforge-core --lib capability_timing -- --ignored --nocapture` |
| How promptly a cancelled 24 MP render stops, in the transform pass and mid colour chunk, against its 25 ms bound, release only | `cargo test --release --locked -p luxforge-core --test cancellation -- --ignored --nocapture cancelled` |
| Inspect a capture | `cargo xtask check-capture --image PNG [--orientation N] [--aspect RATIO] [--canvas LEFT,TOP,RIGHT,BOTTOM]` |
| How far one frame is from another over the photograph alone: mean, worst 16 × 16 block, p99 and signed mean ΔL\* in CIEDE2000, with the pointwise and spatial verdicts of the [GPU preview limits](../design/gpu-preview.md#the-preview-error-limit), as JSON. Two PNGs and the photograph's rectangle, or two frames of an evidence run, whose recorded rectangle it reads; `--class` makes a miss a failure. Nothing is launched | `cargo xtask preview-error --candidate PNG --reference PNG --photo-rect LEFT,TOP,RIGHT,BOTTOM [--class pointwise\|spatial] [--output NEW_FILE]`, or `--evidence DIR --candidate-frame N --reference-frame N` in place of the first three |
| The GPU qualification corpus, `fixtures/preview/corpus.json`: every source and recipe, each at Fit, 33%, 50% and 100%, checked against the committed descriptors, each source re-hashed on this host and each RAW entry resolved through the private RAW manifest. A source it could not check here makes the run incomplete (exit 3), never a pass | `cargo xtask preview-corpus [--manifest FILE] [--output NEW_FILE]` |
| The release gate of the GPU-first renderer ([image correctness](#image-correctness-exact-and-reference-buffers)): every stack of the corpus rendered on the reference renderer and on the GPU at Fit, 33%, 50% and 100%, each output kind the GPU renders held to its recorded limit ([GPU-first](../design/gpu-first.md#the-contract)). The picture is two kinds, each drawn by the photo surface's own drawing on a headless device from the photograph's source held on the GPU as the editor holds it: at rest, the editor's GPU picture of the stack (its tiles at full resolution reduced to the view at Fit, 33% and 50%, its view plan over the visible window at 100%), gated against the reference frame reduced to the view's size by an independent linear-light reduction (its visible region at 100%); in motion, the frame a drag draws over the boundary the surface derives from the source, reported against the picture at rest it settles to and against the reference with the same statistics and limits but not gated, since what a drag's frame is held to is an open owner question ([GPU-first](../design/gpu-first.md#proposals-with-recorded-defaults)). `--gate-motion against-rest` or `--gate-motion against-reference` gates it, so a run shows its misses as failures. Export is judged over the whole output stage: each stack streamed in tiles by the desktop's GPU tile worker, as the export lane streams it, after the reference frame's render has stored its estimates, its codes against the reference export's by the display limit of the stack's class, and a second stream on a second device the same bytes; a stack the GPU cannot export there is a gap naming why. The histogram and clipping counts are judged over the whole output stage too: each stack's tiles at full resolution, as a committed job plans them, drawn by the photo surface's own drawing for their counts alone and counted by its histogram reduction, against the core's reducer over the reference frame, by the earth mover's distance within a quarter of a code on each of R, G, B and luminance, the luminance histograms from the tiles read back whole, and each clipping counter within 0.1% of the output pixel count; the summed bin difference, the bin differences at 2 and 4 codes, the shares of pixels one, two and more codes from the reference frame's and, for a stack past a limit, both sides' bins are reported beside them; a stack whose tiles the GPU cannot draw, or whose tiles read back are not the frame it counted, is a gap naming why. Samples are judged at a 5 × 5 grid of points over the output stage: each stack's points read by the first tile worker as `render.sample` reads them, one call, against the reference frame's bytes there by the display limit of the stack's class and against the byte the picture at rest shows there at 100%, drawn over a window around the point, which each must equal; a point the reference answers is a gap naming why. The high-zoom minimap's overview is judged over the whole output stage too: each stack's picture at rest planned at 200%, its tiles carrying the overview's reduction, drawn by the photo surface's own drawing and the overview (at most 256 × 256) read back, against the reference frame reduced to its size by the independent linear-light reduction, by the display limit of the stack's class; the core's own reduction of the reference frame is reported beside it; a stack whose overview the GPU cannot draw is a gap naming why. It builds the desktop crate's harness in release, launches no editor, re-hashes every source after the run and writes `report.json`, `summary.md` and the frames of every judged cell past a limit (`--frames all` for every cell). A judged cell past a limit fails it; a cell that could not run, a host without an adapter or a selection (`--zoom`, `--kind`, `--families`, `--recipes`, `--sources`) makes it incomplete (exit 3), never a pass | `cargo run --release --locked --package xtask -- gpu-qualification --output NEW_DIR [--manifest FILE] [--fixtures DIR] [--zoom fit\|33\|50\|100\|all] [--kind picture-at-rest\|picture-in-motion\|histogram\|sample\|export\|export-resized\|export-16bit\|export-sharpened\|overview\|all] [--families F,...] [--recipes ID,...] [--sources ID,...] [--frames missed\|all] [--gate-motion against-rest\|against-reference]` |
| The GPU colour programs on this host's device, each against its CPU unit over a dense synthetic grid by the pointwise limits and the finiteness rule, every shipped program against the photo surface's own prelude, the plan conversion, and the precision of the transcendentals the programs use. Without an adapter each device test prints that it was skipped | `cargo test -p luxforge-app gpu_colour -- --nocapture` |
| The GPU Presence program on this host's device: every kernel against the CPU filter it transcribes on synthetic planes (box means at several run lengths, minima, both guided filters, the reductions, the upsample, the soft clip and the atmospheric light), every Presence combination against the CPU frame by the spatial limits, and the program against the photo surface's own spatial convention. Without an adapter each device test prints that it was skipped | `cargo test -p luxforge-app gpu_presence -- --nocapture` |
| The GPU Detail program on this host's device: every kernel against the CPU kernel it transcribes on synthetic planes (the Oklab conversion, the B3 and Gaussian smoothing, sharpening's blur and guide, one level's shrinkage, sharpening's change of lightness and the reconstruction), the precision of `tanh`, both units against the CPU's at full resolution and at a proxy's scale by the spatial limits, the shared pass pipelines, the budget's charge at Fit, and the program against the photo surface's own spatial convention. Without an adapter each device test prints that it was skipped | `cargo test -p luxforge-app gpu_detail -- --nocapture` |
| The GPU grain program on this host's device: its hash, keys and lattice values against the study's frozen vectors bit for bit, the program against the `f64` reference and the CPU unit by the pointwise limits at full resolution (positions past 2^16 included), a 100% window and the picture at rest's tiles under a straightened crop against the whole frame bit for bit, Fit's reduced stages against the reference at their footprint and the study's statistics, and a neutral draft as the exact identity. Without an adapter each device test prints that it was skipped | `cargo test -p luxforge-app gpu_grain -- --nocapture` |
| The GPU mask coverage programs on this host's device: each kind's coverage, read back from the photo surface's masked step, against its CPU field by the half-coverage contour rule at Fit and exact, finiteness over the extreme grid, a stroke painted over 200 ticks, every coverage program against the surface's own prelude and the masked plan conversion. Without an adapter each device test prints that it was skipped | `cargo test -p luxforge-app gpu_mask -- --nocapture` |
| A program class's families of the GPU preview corpus alone, every GPU frame against the reference frame at the view's size by its recipe's class: the release gate's selection, which is incomplete (exit 3) because it is not the whole corpus ([performance](../specs/performance.md#gpu-qualification-against-the-reference)) | `cargo run --release --locked --package xtask -- gpu-qualification --output NEW_DIR [--manifest FILE] --families F,... [--zoom fit\|33\|50\|100]`, the colour programs' families being `basic,tone-curve,mixer,vignette,grain,colour-stack,crop,lens-perspective`, the masks' `mask-linear,mask-radial,mask-brush,mask-luminance-range,mask-colour-range,mask-composed`, `presence` and `detail`, and the repair program's `repair-clone,repair-heal,repair-patch` |
| The per-frame light's reduction factor: for every Dehaze stack of the measurement's cells, at 100% in the largest window the M4's display holds and at Fit behind the corpus's straightened crop, the GPU frame drawn with each candidate light — emulated on the CPU at a block stage reduced by 16, 8, 4, 2 and 1 per side, with and without Detail, and the reference's own — handed to the plan's light planes, against the reference frame of the view by the spatial limits, beside each light's error ([performance](../specs/performance.md#the-per-frame-lights-reduction-factor)); `LUXFORGE_GPU_CORPUS_SOURCES=ID,...`, `LUXFORGE_DEHAZE_DRAGS=ID,...` and `LUXFORGE_DEHAZE_VIEWS=100%,fit` run only those | `LUXFORGE_GPU_CORPUS_OUTPUT=NEW_DIR LUXFORGE_GENERATED_FIXTURES=DIR [LUXFORGE_RAW_MANIFEST=FILE] cargo test --release -p luxforge-app gpu_dehaze_reduction_factor_candidates -- --ignored --nocapture` |
| Process failure checks; macOS measurement, `--samples` defaults to 5 launches per workload | `cargo xtask hardening --binary PATH --output NEW_DIR`, `cargo xtask measure --binary PATH --output NEW_DIR [--samples N]` |
| The catalog's provisional performance targets in one report, `catalog-measure.json` with `catalog-measure.md` beside it: every row with its p50/p95, scope, cache state and the load at its step's start and end, and a `not_measured`, `skipped` or `failed` row with its reason for anything not taken. Its data is made under the output's `scratch/`: generated files, photographs and JPEGs, a tree and a folder of copies of those JPEGs, a tree of hard links to them, and a RAW trip copied from the corpus (`--raw-corpus`, else `LUXFORGE_RAW_CORPUS_DIR`; its rows are skipped when it is absent). It times `browse.view` and `browse.rows` at the design's scale, the first browse of the trip as an indexed folder (the first screen, every file, event and moment, every grid preview), returning to it and developing its picks, a first index of the tree of copies and of the tree of hard links (200,000 links at full scale, 400 sharing each JPEG's file identity; its rows skipped where the file system refuses hard links), each with the owner's round trips sampled throughout, the preview bracket check per run (the core's ignored bench `bracket_probe_per_run`), idle CPU with the watchers armed in the core and in the editor, and a Basic drag through `editor-latency` alone, during indexing and during a preview backlog. `--card PATH` browses the mounted camera card that path is on, as a card, for a first browse from a card reader; without it those rows are skipped. `--samples` defaults to 30, and a first browse takes at most 5. `--scale tiny` proves the harness in minutes and claims nothing. Its desktop step (`xtask/src/catalog_probes/`) times, through background evidence launches of the editor, grid scroll over the folder (the updates that adopt each offset), loupe stepping with the look-ahead warm (in display frames of the observed frame interval, and in ms) and a held arrow at 30 ms, the 100% focus check from a full-size embedded preview and, over the trip, from a development per camera (skipped without it), and the decoded grid and loupe previews the editor held meanwhile, each probe run on its own: one that fails is one `failed` row of its own (`desktop.probe.<run>`) naming its run directory, beside the other runs' rows; the Develop switch is a row it reports `not_measured` until it is built. Not part of `verify`'s timing tier | `cargo run --release --locked --package xtask -- catalog-measure --output NEW_DIR [--samples N] [--scale tiny\|full] [--only STEP] [--binary PATH] [--raw-corpus DIR] [--card DIR]` |
| A read-only probe of a camera or phone connected by cable (macOS): discovery and listing times, files by extension, part reads at several offsets and sizes, thumbnails, capabilities, how long the main queue made a block wait beside those requests, one digest of the listing to compare before and after a journey, and the device's USB link speed and whether it looks held back by its cable; `--transfers` also times whole-file reads several ways (never yet completed on a real device); written as `report.json` and `report.md`, naming no file and no identifier. `--compare` checks sampled ranges against the same card's files read from a folder. With no device connected within the timeout it fails; it is not part of `verify` | `cargo xtask device-probe --output NEW_DIR [--compare CARD_DIR] [--timeout SECONDS]` |
| What optional usage statistics cost, opted out against opted in, in one report, `usage-measure.json` with `usage-measure.md` beside it, every row with its scope and the one-minute load at its step's start and end ([acceptance](../design/usage-statistics.md#acceptance-and-evidence)). In the xtask process: one collector record while collection is off, into a bank with room, into a full bank and from four threads while a fifth detaches windows, `Supervisor::interacted` and the keyed image ID (`producer`); one fresh read of the process counters the statistics sampler takes (`sampler`); and a catalog owner's import, preparation, Basic commits and exports of each `--source` with an in-memory collector started or not (`owner`). Through background launches of the release editor: `editor-latency --mode drag --usage MODE` per source and mode, off, fast, slow and offline in rotating order (`drag`); two ten-second idle windows presented and two hidden after the statistics clock's move, off, fast and offline (`presence`); and the close five seconds after the clock's move, off, fast and while the slow receiver holds the request (`quit`). `--only` takes a comma-separated list of components; `--repeats` defaults to 3 and `--samples` to 30. The in-process components need a release xtask, which the command checks. Not part of `verify`'s timing tier | `cargo run --release --locked --package xtask -- usage-measure --output NEW_DIR --source JPEG [--source JPEG]... [--binary PATH] [--samples N] [--repeats N] [--only producer,sampler,owner,drag,presence,quit]` |
| What an HDR merge costs at photo size, in one report, `hdr-merge-measure.json` with `hdr-merge-measure.md` beside it, every row with its scope and the one-minute load at its step's start and end ([acceptance](../design/hdr-merge.md#evidence-and-acceptance)). It writes each workload's synthetic handheld bracket (`luxforge_testkit::hdr_bracket` at 24 or 60 MP, 3 or 9 frames, a moving ball) under the output's `scratch/` and runs every merge in a worker process of its own (the command itself, `--worker`) through the JSON API on an in-process owner over a new catalog: `cold`, one merge in each of `--cold` new processes (default 3); `warm`, one process with a first merge, `--warm` more (default 5), `--cancellations` (default 3) cancelled as the second input is read, as alignment begins, half way through the chunks and as the last chunk is written, and `browse.rows`, `render.sample`, a Basic commit and a JPEG export of the generated 24 MP JPEG, `--rounds` each (default 10), alone and beside merges in the same owner; `reopen`, a merge of copies of the inputs, undo and redo, then the copies moved away and the catalog reopened in a new process with undo, redo, preparation and export of the result, failing if any HDR merge appears on the activity board or a saved object changes; `editor-drag`, `editor-latency`'s Basic drag on the 24 MP JPEG alone and while a worker merges the largest workload back to back (skipped without a release editor); and `natural`, each `--natural` folder indexed read only into a new catalog, the brackets Select finds and up to three merged with their diagnostics and an exported JPEG (skipped without one). Stages come from the job's phases on the activity board; memory from `resources.read` and the job's accounting every 100 ms. Needs a release xtask except at `--scale tiny`, which runs the test-size bracket to prove the harness and claims nothing. Not part of `verify`'s timing tier | `cargo run --release --locked --package xtask -- hdr-merge-measure --output NEW_DIR [--workloads 24mp-3,60mp-9,24mp-9,60mp-3] [--cold N] [--warm N] [--cancellations N] [--rounds N] [--binary PATH] [--natural DIR]... [--only cold,warm,reopen,editor-drag,natural] [--scale tiny\|full]` |
| What external adjustment modules cost, in one report, `module-measure.json` with `module-measure.md` beside it, every row with its scope and the one-minute load at its step's start and end, under a header naming the machine, the checkout and the editor binary ([measurement](../design/module-manager.md#evidence-and-measurement)). It packages the Split toning example with `module-package` and four more identities from its component and program, installing each through `module.install` into data roots inside the output. `size`: the release editor's text attributed to the packages only `luxforge-wasm` brings in. `first-use`: in this process, the compile with no cache, the cached load, the instantiating call, the program's registration, the probe harness and the probe. `reference`: whole-frame reference renders of the 24 and 60 MP JPEGs with no layer, the vignette and Split toning. `launch`: background launches with none, one unused and five modules installed, to the first render, with idle RSS and CPU. `desktop-first-use`: a launch over an unprobed program, to the reference's picture, the probe and the GPU's picture. `build`: a clean uncached release build of `luxforge-wasm` with Cargo's timings. `--only` takes a comma-separated list of steps; `--launches` defaults to 5 and `--samples` to 30. The first-use and reference steps need a release xtask, which the command checks. Not part of `verify`'s timing tier. On the M4: `tools/cargo-cached build --release --locked -p luxforge-app && tools/cargo-cached xtask generate-fixtures && tools/cargo-cached run --release --locked -p xtask -- module-measure --output artifacts/NEW_DIR` | `cargo run --release --locked --package xtask -- module-measure --output NEW_DIR [--binary PATH] [--fixtures DIR] [--launches N] [--samples N] [--only size,first-use,reference,launch,desktop-first-use,build]` |
| Package; dependency inventory | `cargo xtask package --output NEW_DIR`, `cargo xtask inventory --output NEW_DIR` |
| License, source and advisory policy | `cargo xtask audit`, see [dependencies](dependencies.md) |

Every evidence command refuses an existing output directory: use a fresh `artifacts/<run-id>/`. Default sample counts are functional runs: they prove the journey and give one launch count to quote, not a distribution. A p50/p95 claim needs the explicit counts stated in the [performance plan](../specs/performance.md#sample-counts-for-a-p50p95-claim). Timing commands must use release builds. A [debug build](#test-and-debug-builds) is only lightly optimized, which is why `develop` defaults to release. `check` never implies graphical or dependency-audit acceptance.

### Repository rules

`cargo xtask check-repository` validates the task plans and local links, refusing a link that leaves the repository (an absolute path, or a `..` that climbs out of it) even when its target exists on this host, then applies three rule tables in `xtask/src/repository.rs`. Each row is one rule; a refusal names the file and line, the rule, the token, dependency or message it found, and the table whose row to change.

`SOURCE_RULES` says which files may hold which tokens. A row names its tokens, its scope (directories and file types, since `crates/luxforge-raw/vendor` holds LibRaw's C++ sources), the paths allowed to hold them (a file, a directory, or a module path such as `modules/raw` for `raw.rs` and `raw/`), its match mode, whether it covers test code, whether each allowed path may hold each token on one line only (an expression written once in its home; each file under an allowed directory is a home of its own), and the reason it prints. One matcher serves every row. `Whole` checks an end of the token only where the token has an identifier character there, so `app::` finds `crate::app::State` but not `snapp::`, and `RAW_EFFECT` misses `RAW_EFFECTS`. `Prefix` lets the token run on into a longer identifier, so `mozjpeg` finds `mozjpeg_sys`. A row that covers tests reads every line, comments included. A row that does not skips files that are tests by name (a `tests` directory, `tests.rs`, `*_tests.rs`), modules declared under `#[cfg(test)]` with everything under their directory, `#[cfg(test)]` items, and comment lines. No source rule reads `xtask/src/repository.rs`, which names every token in its rows and tests.

| Rule | Refuses | Where |
| --- | --- | --- |
| `state-layer`, `view-layer`, `widget-crate` | Iced, `luxforge_ui`, `view::` and `app::` in the view model; the core, `OwnerHandle` and `.call(` in the view, its canvases included; the core in `luxforge-ui` | Those directories, tests included |
| `gpu-backend` | Imports from core, UI or Iced in the backend | `crates/luxforge-gpu` |
| `gpu-host-policy` | Software adoption, launch renderer and requested renderer limits in GPU/UI rather than app hosting | `crates/luxforge-gpu` and `crates/luxforge-ui` |
| `jpeg-codec-name`, `jpeg-through-codec` | `mozjpeg` outside `luxforge-jpeg`; decoding JPEG through `image` | Shipped crates' production code |
| `raw-identity` | `"luxforge.raw"` and `RAW_EFFECT` outside the RAW module | Production code under `crates/` |
| `presettable-action` | The refusal `is not a field-patch action` outside `ModuleRegistry::patch_action`, the one answer to whether an action is a presettable field patch (`settings_action` adds the declared analysis steps) | Production code under `crates/` |
| `refusal-text` | The unavailable-effect and full-source-queue messages (`"unavailable effect`, `queue is full`) outside their constructors' homes (`error.rs`, and `api/owner.rs` for the two queues): a client, the desktop included, reads the refusal's code and data (`data.effect_id`, `data.retry`), never its message | Production code under `crates/` |
| `component-kind` | A mask component kind's token (`BRUSH`, `LINEAR`, `RADIAL`, `KIND`, `LUMINANCE_KIND`, `COLOUR_KIND`, `"luminance-range"`, `"colour-range"`) outside the host's kind table (`mask/mod.rs`), each kind's own file and the desktop's drawn-kind table and editors | Production code under `crates/` |
| `one-read-rectangle` | A resample's tap index, `- 0.5).floor()`, anywhere but once, in `Resample::reads` in `render/geometry.rs` | Core production code |
| `cpu-proxy` | The CPU proxy's items (`cpu_proxy::`, `CpuProxy`, `ProxyPhase`, `ProxyCache`, `ProxyKey`, `ProxyStage`, `ProxyOutcome`, `ProxyApproximation`, `ProxyFrame`, `PhaseOutcome::Proxy`, `PreviewIntent::Interactive`, `render_proxy`, `proxy_stage`, `proxy_eligible`, `proxy_cancellable`, `whole_within`, `cpu_proxy_tick`, `cpu_proxy_bounds`) outside the core's `cpu_proxy` and the desktop's `app/cpu_proxy`, and their dispatch sites: the preview worker, queue and result, the crate root's re-exports, and the desktop's `motion.rs` and `preview.rs` | Production code under `crates/` and `xtask/src` |
| `patch-action` | A patch action's declaration (`patch: true`) outside the field-patch module, the RAW module, whose `set-raw` keeps its own merge, and the RAW look, whose `set-look` writes resolved knots a field patch cannot hold | Production code under `crates/` |
| `job-records` | A ring of finished job records, `VecDeque<JobId>`, outside the one job table (`jobs.rs`) | Core production code |
| `job-table` | `Jobs::new` anywhere but once, in the catalog owner's launch (`api/owner.rs`) | Core production code |
| `one-envelope-check` | `mutation.validate()` outside the dispatcher's one envelope check (`Envelope::check` in `api/params.rs`), which checks every mutating method's envelope before any handler runs | Core production code |
| `one-source-preparation` | A synchronous service mode (`allow_sync_source`) and the reads of an original or an artifact (`prepare_file`, `read_bounded_file`, `read_verified`) outside the source work in `editor/source.rs` (`SourceWork::run`, which the owner's source worker and the blocking helpers `EditorService::import` and `EditorService::prepare` share) and the reads' own homes (`source.rs`, `artifacts/`, the re-export in `lib.rs`) | Core code, tests included |
| `desktop-crop-rows` | `CROP_EFFECT`, `ORIENTATION_EFFECT`, `from_value::<CropPayload>` and `from_value::<Orientation>` anywhere in the desktop: it reads a crop, its stage and the orientation ahead of it from `recipe.describe` rows | Desktop production code (`crates/luxforge-app/src`) |
| `declared-crop-angle` | `MIN_ANGLE` and `MAX_ANGLE` outside the frame's geometry (`crop_draft.rs`): the angle's control reads its range, steps and default from the declared parameter | Desktop production code (`crates/luxforge-app/src`) |
| `desktop-start-refusal` | `"Return to the current state before` and `"Waiting for the last request` anywhere in the desktop but once each, as the constants beside `state::edit_refusal` in `state/mod.rs`: a start's refusal is `Editor::gesture_refusal`, whose editable half is the view model's one editability rule (`state::editable_refusal`), and a start site or a model writes the reason it is given | Desktop production code (`crates/luxforge-app/src`) |
| `desktop-group-reset` | `resolve_group_reset` outside the tools panel model (`state/tools.rs`): `ResetGroup` runs the reset the section resolved for the photo and target (`SectionModel::group_reset`) | Desktop production code (`crates/luxforge-app/src`) |
| `evidence-outcomes` | `Settle::`, `settle_step`, `await_step`, `refuse_step` and `capture_next_frame` outside the evidence driver (`app/evidence.rs`): a seam reports what happened as a typed outcome through `Editor::outcome` (`app/outcome.rs`), and only the driver names what a script step waits for and settles, arms or refuses it | Desktop production code (`crates/luxforge-app/src`) |
| `desktop-keeps-no-stack` | `Evaluation` anywhere in the desktop but once in each declared worker home: thumbnail/live coverage in `app/thumbnails.rs` and `app/mask_coverage.rs`, and the request-scoped GPU tile worker in `app/gpu_tiles.rs`: an evaluation holds its source, and a RAW development's planes hold the source worker's memory gate, so one kept between messages would stop the next development from starting | Desktop production code (`crates/luxforge-app/src`) |
| `desktop-keeps-no-preview-job` | `PreviewJob` outside the files that pass one straight through: the message files (`app/message.rs` and each seam's `app/message/<variant>.rs`), the owner tasks (`app/tasks.rs`), the preview request (`app/preview.rs`), and a `draft.set`'s and the thumbnails' answers (`app/gesture.rs`, `app/thumbnails.rs`, `app/mask_coverage.rs`). A planned job holds its stack, so the crop draft, the editor and the view model keep frames and identities only; a token rule cannot see a job kept inside one of those files or inside a carrier type (`Refresh`, `PreviewPayload`) | Desktop production code (`crates/luxforge-app/src`) |
| `render-limits-home` | Renderer-only `RenderPass`, pass thresholds, RGBA frame bounds and spatial tile/halo declarations outside `luxforge-core/src/render/limits.rs` | `luxforge-core` and `luxforge-raw` production code |
| `parallel-limit-home` | The shared non-rendering one-megapixel threshold declared outside `luxforge-raw/src/limits.rs` | `luxforge-core` and `luxforge-raw` production code |
| `draft-preview-rule` | `RawSettingsMode::DraftPreview`, the drafted preview's approximate white balance, outside the one evaluation builder (`editor/evaluate.rs`) and the RAW settings resolver (`editor/source.rs`) | Core production code |
| `test-waits` | `sleep(` and `yield_now`: a test's own sleep, spin or poll loop, outside `luxforge-testbase`'s one wait. The GPU backend’s retirement worker (`luxforge-gpu/src/retirement.rs`) keeps its one production sleep, on one line, so the tests beside it are held to the rule too | `crates/`, tests and comments included |
| `test-gates` | `Condvar`: a test's own gate, outside `luxforge-testbase`'s `Gate` and the core's production blocking points (the source worker's plane gate in `source.rs`, the latest-job worker in `latest.rs`, the reference tile worker in `tiles/reference.rs` and the 100% focus check's one RAW development at a time in `previews/region.rs`), the desktop's mask-coverage handoff and its GPU tile worker | `crates/`, tests and comments included |
| `one-distribution` | A second percentile definition outside `luxforge-testbase`'s `Distribution` (`distribution.rs`): the shapes a hand-written one took (`fn percentile`, `let percentile`, `fn median`, `let median`, `fn p50`, `let p50`, `let p95`) and a nearest-rank rank computed again (`div_ceil(100)`) | `crates/` and `xtask/`, tests and comments included |
| `thread-spawn` | `thread::spawn`, `thread::Builder` and `thread::scope` outside the declared worker homes: the core's source worker and owner loop, API transport threads, the job table's lanes, latest-job worker, reference tile worker and analysis worker, and the catalog's index, preview and library lanes; the folder watcher's thread on Linux and Windows; the desktop's diagnostics log writer and GPU tile worker; the GPU backend’s device-scoped retirement worker; the core's usage statistics worker (`usage/supervisor.rs`); the test kit's process and server threads; `verify`'s component pool; `usage-measure`'s contending producers | Production code under `crates/` and `xtask/` |
| `one-photo-locator` | `["photo_rect"]`: a scenario reading the rectangle the editor records drawing the photograph in for itself, outside the one locator over it (`Frame::photo_rect`, `photo`, `visible_photo`, `photo_edges` in `xtask/src/scenario/pixels.rs`) | `xtask/src/`, tests included |
| `editor-launch` | An editor argument (`"--evidence-dir"`, `"--evidence-script"`, `"--data-root"`, `"--catalog"`, `"--open"`, `"--developer"`, `"--disable-module"`, `"--proof-endpoint"`, `"--window-size"`, `"--evidence-gpu-identity"`, `"--no-gpu-render"`, `"--software-adapter"`, `"--gpu-adapters"`, `"--usage-test-receiver"`, `"--evidence-config"`, `"--evidence-catalog"`, `"--evidence-unsupported-catalog"`, `"--evidence-move-to-applications"`, `"--evidence-select-introduction"`), `spawn_editor` or `editor_args` outside the scenario library's launch envelope (`xtask/src/scenario/launch.rs`) and the hidden-window flag's home (`xtask/src/launch.rs`), which also runs doctor's `--gpu-adapters` | Production code under `xtask/` |
| `registry-assembly` | `register_unavailable(`, `ControlsModule::new(` and `CapabilitiesProofModule::new(` outside the one assembly, `ModuleRegistry::assemble` (`crates/luxforge-core/src/modules/registry/mod.rs`), which the desktop, `luxforge-json` and the harness all call, so test modules join only a developer run | Production code under `crates/` and `xtask/` |
| `raw-manifest-reader` | A RAW manifest read outside the one reader, `raw::manifest` (`xtask/src/raw.rs`): its list named untyped (`["sources"]`) or its fields declared again (`neutral_point:`). `verify` and the `raw-editor` scenario read their manifests through it | Production code under `xtask/` |
| `http-framing` | `ureq_proto::` and `httparse::`, the HTTP/1.1 framing under `ureq`, outside the module transport (`crates/luxforge-net`) | `crates/` and `xtask/`, tests included |
| `shared-gpu-primitives` | A repeated GPU boundary/plane-format or pass-shape enum outside `luxforge-gpu-types`; executable light references retain their separate backend meaning | `crates/` production Rust |
| `no-pixel-image-handle` | `Handle::from_rgba`, which uploads a new texture each time it is made | `crates/` and `xtask/`, tests included |
| `srgb-transfer-function` | `12.92`, the sRGB transfer function's linear-branch slope, outside the core's production copy (`crates/luxforge-core/src/colour.rs`) and the one shared test reference (`luxforge_reference::srgb`); a decode/encode transcription is always found by its slope, whichever spelling of the threshold (`0.04045`/`0.0031308` or `0.040_45`/`0.003_130_8`) it uses | `crates/` and `xtask/`, tests included |

`DEPENDENCY_RULES` says which crate may depend on what. A row names the dependencies it refuses (a crate, any of a list of crates, a name prefix, a crate with a feature, every dependency, or any workspace crate: a `luxforge` name or any path), the manifests it reads (`""` for the workspace root, `crates/*` for every crate), the tables it reads (normal, dev, build or `workspace.dependencies`; a target-specific table counts as the table it names), the crates allowed to declare them, and its reason. A dependency is known by its key and by the package it renames, in any spelling: a key line, a dotted key, an inline table, a multi-line value or its own `[dependencies.name]` table.

| Rule | Refuses |
| --- | --- |
| `image-jpeg-feature`, `workspace-image-jpeg` | `image`'s `jpeg` feature in a shipped crate's normal dependencies or in `workspace.dependencies`; tests and tools add it for themselves |
| `mozjpeg-links` | A `mozjpeg*` dependency of a shipped crate other than `luxforge-jpeg` |
| `jpeg-codec-users`, `jpeg-codec-leaf` | A dependency on `luxforge-jpeg` from any crate but `luxforge-core`; any workspace crate or path in `luxforge-jpeg`'s manifest |
| `independent-references` | Any workspace crate or path in `luxforge-reference`'s manifest |
| `core-free-test-base` | Any workspace crate or path in `luxforge-testbase`'s manifest, so the core's and the widget crate's tests can use its gate, wait and distribution |
| `photo-free-xtask-cli`, `xtask-cli-no-photo-dependencies` | A workspace/path dependency or an image, native compiler/codec/database or GUI/GPU dependency in `xtask/cli`'s manifest, in any dependency table; lightweight checks and audits must build independently of the photo tools |
| `http-client-crates` | A dependency on `ureq` or `ureq-proto` from any crate but `luxforge-net`, whose module transport is the one HTTP client |
| `core-links-no-wasm-engine` | `luxforge-wasm` in any dependency table of `luxforge-core`: external modules reach the core through `RegistryOptions::external`, so neither the core nor its tests build an engine |
| `wasm-engine-home` | A `wasmtime*` dependency in any table of any crate or `xtask` but `luxforge-wasm`; run a component through its `WasmHost` |
| `core-links-no-network` | `rustls`, `rustls-platform-verifier`, `ring`, `ureq`, `ureq-proto` or `security-framework` in `luxforge-core`'s normal, dev or build dependencies: the transport and the Keychain store are `luxforge-net`'s, given to the host through `HostConfig`, so the core and its test binaries link neither |
| `headless-cli` | A normal dependency of `luxforge-cli` on the GUI stack (`iced`, `iced_wgpu`, `wgpu`, `naga`, `rfd`, `luxforge-ui` or `luxforge-app`), so building the headless `luxforge-json`, `luxforge-ctl` and `luxforge-mcp` builds no window, renderer, shader compiler or dialog crate |
| `core-qualification-only-in-tests` | `luxforge-core`'s `qualification` feature turned on by a normal, build or workspace dependency: the CPU filters it exposes (`luxforge_core::qualification`) are for the desktop's GPU readback tests, so only a `[dev-dependencies]` table turns it on |
| `allocation-counter-only-in-tests` | `luxforge-process`'s `allocation-counter` feature turned on by a normal, build or workspace dependency: the counting allocator it exposes (`luxforge_process::allocations`) is for test binaries that hold a path to an allocation budget, so only a `[dev-dependencies]` table turns it on |
| `std-only-gpu-types` | Any dependency in any table of `luxforge-gpu-types`; shared formats, extents and conventions use only `std` |
| `core-ui-free-gpu-backend` | Core, catalog, source/codec, host, Iced or UI dependencies in any dependency table of `luxforge-gpu` |
| `gpu-backend-qualification-only-in-tests` | The backend’s `qualification` feature in a normal, build or workspace dependency; production readback uses the bounded tile worker |
| `gpu-free-core` | A normal or build dependency of `luxforge-core` on a GPU or GUI crate (`iced`, `iced_wgpu`, `wgpu`, `wgpu-core`, `wgpu-hal`, `wgpu-types`, `naga`, `rfd` or `luxforge-ui`): a module's GPU program is WGSL text the photo surface executes, and the core's tests may validate it with `naga` as a dev-dependency |

`SENDER_RULES` says which messages product code must send. A row names a message enum and the file that declares it, the file whose `match` handles it, the directories read for senders and the scripted drivers whose constructions do not count. Every variant needs a sender: a production line (tests skipped as for a source rule) outside the drivers that holds `Enum::Variant` under the `Whole` matcher. In the handler, a line that begins with a variant is its match arm, not a sender; elsewhere rustfmt may begin a line with a construction, and it counts.

| Rule | Refuses |
| --- | --- |
| `widget-sent-controls` | A `ControlMessage` variant (`app/message/control.rs`) that only the evidence driver (`app/evidence.rs`) or a test constructs: evidence and tests drive a control through the message its widget sends, such as a slider's `Fraction` and `Released` |

The check also refuses a stale row: one that reads no file, names a path that does not exist, or shares another row's name.

`check-repository` also reads each standalone service package under `services/` (today `services/usage-ingest`): a package with its own empty `[workspace]` and `Cargo.lock`, listed in the root workspace's `exclude`, GPL-3.0-or-later, with a `NOTICE.md`, whose every dependency in every table is pinned `=x.y.z` (no path, git or Luxforge crate) and whose lockfile holds only checksummed crates.io releases beside the local package and is not merged into the desktop `Cargo.lock`. A service's tests run with `cargo test --manifest-path services/NAME/Cargo.toml`; `cargo xtask check` and the desktop builds do not build it. `cargo xtask audit` runs the same licence, source and advisory policy over each service's lockfile, with no advisory exceptions.

A task that finishes a concept adds the rule that keeps it single as a row of one of these tables, with a test that shows an allowed and a refused path; it never writes a bespoke check. A deliberate new home for something a rule confines is a change to that row's allowed paths, made in review.

Images under `docs/` (design boards and screenshots) are committed as minimized WebP at full resolution, never PNG: the smallest encoding whose SSIM against the rendered PNG is at least 0.995. The conversion script, `convert.sh`, is the maintainer's and is kept outside the repository; there is no repository command for it.

### When to verify

Verification is for finished work. Several agent sessions share the owner's M4, and a whole-workspace
test run, a rendered tier or a timing run occupies most of its cores while it runs and skews any
timing run elsewhere on the host. Run each check where its answer can change what happens next:

| Stage | Run |
| --- | --- |
| Editing | The tests for the code you are changing: `cargo test -p CRATE FILTER`, narrowed to one binary with `--lib` or `--test NAME`. For a rendered change, the one smoke scenario that covers it, against a current release build. Nothing whole-suite and nothing timed. |
| Change complete: code, tests and docs | `fmt --all`, `xtask check-repository` and Clippy on each crate you changed (`clippy --locked -p CRATE --all-targets -- -D warnings`), then `verify --tier quick`, once, before handing off. Watcher changes also require `test --native-watchers` on each changed platform. After a failure your change caused, fix it and rerun only what failed (the named test or the one scenario), then `quick` once more. A failure it cannot have caused is reported as failed, by name, and neither investigated nor rerun. |
| Documentation only | No tier: `xtask check-repository`, `xtask lint` and `fmt --all -- --check`. |
| Integration point | `rendered` for a change touching rendering or the UI; `timing` for a change under `crates/` that can affect cost. |
| Milestone claim | `full`, with `--manifest`. |
| Release | `gpu-qualification` with `--manifest`, the release gate: `full` runs it after its scenarios. |

Timing runs wait until feature work is complete: the `timing` tier, `editor-performance`,
`editor-latency`, `detail-performance`, `detail-grid-performance`, `measure`, the drag-tick benchmark
([software adapters](../specs/performance.md#software-adapters)) and every `--samples 30` distribution. A figure taken
mid-implementation measures code that is about to change, on a host loaded by builds and tests. The
exception is work whose subject is performance (a budget, a regression, an optimization), where
measurement is the feedback: iterate with the one targeted command at its default sample count, and
take the claimed distribution and the before/after once, at the end.

While changing what the GPU draws, iterate on `gpu-qualification` with a selection (`--families`,
`--recipes`, `--sources`, `--zoom`) of the stacks the change touches; a selection is incomplete, never
the gate's pass, and the gate itself runs once, with `--manifest`, on the integrated branch.

When work is split across agents, each agent runs targeted tests while working and `quick` at
hand-off; the integrator runs `rendered`, `timing` and `full` once, on the integrated branch.

### Image correctness: exact and reference buffers

The GPU is the renderer of record and the CPU's `luxforge_core::render` is the reference renderer
([GPU-first](../design/gpu-first.md)), so a claim about pixels rests on one of two kinds of test:

- **Exact-buffer tests** hold the reference renderer, and every CPU path that still supplies an
  output (the CPU proxy of a session without a GPU, the reference histogram, samples and export),
  to frozen fixtures and to the
  independent `f64` references in `luxforge-reference`, byte for byte or within the precision that
  crate declares. They are ordinary tests, so `check` and hosted CI run them.
- **Reference-buffer tests** hold what the GPU renders to what the reference renderer computes,
  within a declared tolerance: each program against its CPU unit on synthetic grids (the `gpu_*`
  tests in the commands above), which is what enables a program, and every corpus stack at every view through `gpu-qualification`, the release
  gate, by its output kind's tolerance (`luxforge_reference::tolerance`): the picture at rest
  against the reference frame at the view's size, gated, and a drag's frame against the picture at
  rest it settles to and against the reference, reported and not gated while the owner's question
  stands. Bit identity is never asked of the GPU: on one machine and driver its frames are
  identical frame to frame, and across machines the last digit may differ.

A kind the GPU does not render yet is reported as such by the gate, neither a pass nor a failure,
and the reference renderer's exact-buffer tests stand for it. A host without a GPU adapter proves no
tolerance: each `gpu_*` test prints that it was skipped and the gate is incomplete.

### Test and debug builds

The `dev` profile, used by `cargo xtask` and `develop --debug` and inherited by `test`, compiles at
opt-level 1 with debug assertions and overflow checks on, and builds dependencies without debug
info. The pixel tests are the reason: on the M4 the five slowest test binaries take 139 to 150 s
at opt-level 0 and 17 s at opt-level 1, for a new worktree's first test build of 97 s rather than
56 s and a rebuild after a one-function edit in `luxforge-core` one to five seconds longer.
Building dependencies at opt-level 3 saves no test time and adds 21 to 23 s to the first build.
Only the `luxforge-app` package uses opt-level 0 in the test profile. Most desktop tests drive
state transitions around the core. Optimizing the harness costs more than it saves on those
tests. The core, widgets, renderers and codecs keep their optimized pixel loops.
To step through code in a debugger, build that once with `--config profile.dev.opt-level=0`.
A dev build is not a timing build; timing uses release.

Every build compiles the bundled SQLite with `SQLITE_DEFAULT_MEMSTATUS=0`, set through
`LIBSQLITE3_FLAGS` in `.cargo/config.toml`. With SQLite's allocation statistics on, every allocation
in every connection takes one process-wide mutex. Nothing reads those statistics, and with many
threads opening catalogs at once, as the tests do, most of their time goes to contending for it.

The RAW build enables `cc`'s `parallel` feature: LibRaw, librtprocess, RawSpeed and pugixml
translation units compile concurrently within Cargo's jobserver budget. It changes compilation
scheduling, not optimization flags or runtime parallelism. Set `CARGO_BUILD_JOBS` or Cargo's `-j`
when a build needs a smaller share of a busy host; the default is Cargo's detected CPU count.

Every integration-test binary links the whole of `luxforge-core`, so the core's integration tests
are grouped into one binary per area, one module per file: `basic` (Exposure, white balance, Tone,
Colour), `modules` (the mixer, Presence, the vignette, grain, the controls proof, presets and the
field-patch conformance suite), `mask` (the kind-conformance suite, whose one checklist every
component kind passes against its reference through one adapter per kind, each kind's own tests,
the command family through the JSON method table, the coverage grid, geometry survival and masked
edits on both paths), and `cancellation`, which holds the ignored release timings and stays apart
so they never share a process with the pixel tests: how promptly a cancelled 24 MP render stops,
against its 25 ms bound (filter `cancelled`), and the cost of `resources.read` (filter
`resources_cost`, run alone so its first half runs in a process that has touched no GPU). Narrow a
run with the module path, for example `cargo test -p luxforge-core --test basic white_balance::` or
`--test mask range::`. `luxforge-cli`'s process tests are one binary, `json_cli`, one module per
slice: `process`, `presets` and the ignored authentic RAW journeys in `raw`
(`cargo test -p luxforge-cli --test json_cli presets::`).

External modules' tests narrow by crate and filter: the package reader and manifest in the core
(`cargo test -p luxforge-core module_package`), the store and lifecycle methods
(`cargo test -p luxforge-core module_install`, and `--test json_cli modules::` for relaunches of
`luxforge-json`), the engine (`cargo test -p luxforge-wasm`, which builds its components from WAT
in the test), the GPU backend's external programs (`cargo test -p luxforge-gpu external_program`),
the desktop's first-use probe (`cargo test -p luxforge-app gpu_probe`) and its install, review
and uninstall gestures (`cargo test -p luxforge-app external_modules`), and the SDK's identity
harness over the example (`cargo test -p luxforge-module-sdk`). The harness and
`module-package` build module crates for `wasm32-unknown-unknown`, which `rust-toolchain.toml`
installs with the pinned toolchain.

Test helpers are split by whether they name a core type. `luxforge-testbase` holds what needs none:
the gate, the wait and the distribution, the loopback `TestServer`, the proof endpoint
`ProofEndpoint` and the fixture and scratch paths (`paths`). `luxforge-testkit` holds what does:
`client`, `fixtures`, `JsonProcess` and `proof_protocol`. `luxforge-core` names only the base, so
testing the core compiles it once: a dev-dependency on the kit, which depends on the core, would
compile the core a second time for every core test build, `--lib` included. On the M4, touching
one core source file and rebuilding `cargo test -p luxforge-core --lib --no-run` takes 4.6 to 7.0 s
with that second build and 2.7 to 3.3 s without it (three runs each, one-minute load 5 to 11 on a
shared host). The core's integration binaries compile the kit's `client.rs` and
`fixtures.rs` in through `#[path]` modules and name themselves `luxforge_testkit`
(`extern crate self as luxforge_testkit;` in each `main.rs`), so a helper call reads the same in
every crate's tests; a helper those binaries need goes in those files, and one the core's unit
tests need goes in the core's own test-support modules (`editor/test_support.rs`,
`capabilities/testing.rs`, `artifacts/testing.rs`). The independent references and their studies,
the mask, brush and range studies among them, live in `luxforge-reference`, one module per study
(`cargo test -p luxforge-reference --test studies tone::`).

### Build caches and worktrees

Cargo already shares downloaded sources through `CARGO_HOME`; compiled outputs normally belong to
each worktree's `target/`. A common `CARGO_TARGET_DIR` can reuse matching dependency artifacts,
but concurrent Cargo commands contend for its build lock, and final executable paths are shared.
An editor or harness must not resolve a binary another branch can replace while it is verifying.
Keep separate target directories for concurrent worktrees. The harness resolves the configured
target directory through Cargo metadata, so an isolated `CARGO_TARGET_DIR` works.

Agents on macOS and Linux use `tools/cargo-cached` in place of `cargo`. It selects the pinned
[sccache 0.18.0](https://github.com/mozilla/sccache/releases/tag/v0.18.0) installation at
`$HOME/.local/share/luxforge/sccache/0.18.0/bin/sccache`; it is installed on the owner's Mac.
A new machine can bootstrap it with ordinary Cargo (or the checksum-verified prebuilt release):

```sh
cargo install --locked --version 0.18.0 --root "$HOME/.local/share/luxforge/sccache/0.18.0" sccache
```

No global Cargo configuration or shell profile is changed. Every worktree selects the same tool
and the same local cache, while keeping its target directory. The wrapper covers both the initial
Cargo command and the Cargo children `xtask` starts:

```sh
tools/cargo-cached test -p luxforge-core --lib FILTER
tools/cargo-cached xtask verify --tier quick --output artifacts/quick-cached
tools/cargo-cached --cache-stats
```

The conservative policy in `.cargo/sccache.toml` and the wrapper is deliberate:

- Native compilation re-preprocesses every time (`SCCACHE_DIRECT=false`), so changed headers,
  newly appearing optional headers, time macros and include selection enter the content key.
- Path normalization and sloppiness settings are disabled. Checkout paths remain part of cache
  identity; `__FILE__`, debug paths and literal path data cannot be substituted from another tree.
- Rust caching is limited to registry leaf libraries, with no explicit `--extern` dependencies.
  Workspace Rust always compiles normally, including release. All dependency consumers bypass
  sccache, covering both direct procedural macros and macros re-exported through other libraries:
  a macro can read a file that rustc's dependency information does not track.
- Compiler choice, flags, incremental compilation and target directories are preserved. The native
  key also incorporates the compiler versions and macOS SDK metadata. Complex custom compiler
  commands remain uncached. A conflicting `RUSTC_WRAPPER` fails explicitly.
- The versioned `safe-v1` cache has a 10 GiB limit at
  `$HOME/.cache/luxforge/sccache-0.18.0-safe-v1/objects`. A dedicated Unix socket serves every
  worktree, so agents neither restart each other's servers nor reach a path-normalizing cache.
  Inherited sccache settings are removed, and only the local disk backend is configured. The
  wrapper checks the running server's location, normalization and preprocessing policy before
  compiling, refusing a mismatch rather than stopping a server another build may be using.

This trades some cross-worktree reuse for correctness. Registry leaf compilations can be shared;
workspace native objects retain their path identity and are primarily reused within their own
worktree. The upstream [native cache limitations](https://github.com/mozilla/sccache/blob/v0.18.0/docs/Local.md)
and [Rust restrictions](https://github.com/mozilla/sccache/blob/v0.18.0/docs/Rust.md) explain why the
broader modes are avoided. Build scripts, linking, Clippy checks and tests still run normally;
a cache hit never counts as verification.

For diagnosis, `LUXFORGE_CACHE_OFF=1 tools/cargo-cached ...` bypasses the compiler cache and invokes
Cargo with the caller's environment; the build volume and the build slots below still apply. `LUXFORGE_SCCACHE_ROOT` selects a different pinned installation;
`LUXFORGE_SCCACHE_CACHE` selects an isolated cache/server for probes. Never use those overrides to
share one cache directory between separate servers. The cache probes use their own temporary
namespace and stop only their own server:

```sh
python3 -m unittest discover -s tools -p 'test_compiler_cache.py' -v
```

They compile and execute fixtures to verify native hits and invalidation of changed header content
with restored timestamps, new optional includes and changed flags; independent checkout paths and
literal path data; Rust leaf hits and invalidation of source and `env!` values; workspace bypass;
and a re-exported procedural macro reading a changed, untracked file. Run them when changing the
cache wrapper or policy, followed by the finished-work quick tier. Linux uses the same wrapper
with its own native compilers; Windows uses ordinary Cargo pending a native wrapper check.

The two large vendored native builds, the RAW decoders and the diffusion runtime, are also kept as
finished static libraries under `$HOME/.cache/luxforge/native` (`tools/native_cache.rs`, a module of
their build scripts), so a new worktree, profile or feature set links them instead of compiling them
again. An entry is named by the content of every source and patch, the compilers, their flags, the
target, the optimization level and the macOS SDK, never by the checkout's path. Entries unused for 30
days are removed. `LUXFORGE_NATIVE_CACHE` names another directory; empty turns it off.

Parallel native compilation and the compiler cache stay because they cut the RAW crate's build
time. Judge a change to either by building `cargo build --locked -p luxforge-raw --timings` in
fresh target directories before and after.

### The build volume and build slots

Several agent sessions share the owner's M4. `tools/cargo-cached` keeps them from slowing each other
down in two ways.

**Build volume.** Build output is millions of small writes. On the system volume, `fseventsd` and
Spotlight process every one of them, and a backlogged `fseventsd` delivers change notifications
minutes late. When `/Volumes/LuxforgeBuild` exists, the wrapper makes a worktree's missing `target`
a link to that worktree's own directory on it, `targets/<worktree>-<hash>`. Every Cargo then builds
there, wrapped or not, and Cargo metadata still reports `target`. An existing `target` directory is
never moved: remove it (`cargo clean`) to move that worktree's builds onto the volume.
`LUXFORGE_BUILD_ROOT` selects another root, and setting it empty turns the link off. An explicit
`CARGO_TARGET_DIR` is left alone. The owner creates the volume once, with Spotlight off and no
FSEvents log:

```sh
diskutil apfs addVolume disk3 APFS LuxforgeBuild    # the container of the system volume (diskutil list)
sudo mdutil -i off -d /Volumes/LuxforgeBuild
sudo mkdir -p /Volumes/LuxforgeBuild/.fseventsd && sudo touch /Volumes/LuxforgeBuild/.fseventsd/no_log
```

Removing a worktree, or running `cargo clean` in it, removes only the link, not the directory on
the volume. `tools/cargo-cached --prune-targets` lists the volume directories no worktree links to
any more, and `--prune-targets --delete` removes them.

**Build slots.** At most `LUXFORGE_BUILD_SLOTS` (default 3) building commands run at once on the
host. Any further command prints the commands holding the slots and waits its turn.
`tools/cargo-cached --slots` lists the holders. Oversubscribing the cores makes every build and test
run slower and pushes hang bounds past their limits, so queueing finishes more work.

Commands that build nothing take no slot: `fmt`, `metadata`, `tree`, `clean` and the wrapper's own
options. `xtask develop` takes none either, since its editor stays open. A whole `xtask verify` or
`check` holds one slot from start to finish, and the Cargo commands it starts inherit that slot
(`LUXFORGE_BUILD_SLOT`). A slot is a directory under `~/.cache/luxforge/build-slots` that names its
owner's pid and start time. A slot whose owner has exited is reclaimed by the next command, so a
killed build never blocks one for long. `LUXFORGE_BUILD_SLOTS=0` turns the limit off for a run.

`python3 -m unittest discover -s tools -p 'test_build_slots.py' -v` tests the link, pruning,
queueing, reclaiming, exit status and exempt commands against a fake Cargo. CI runs it.

### Further workflow tuning

Keep rustfmt and Clippy: formatting and compiler-aware Rust diagnostics have different jobs, and
there is no measured equivalent replacement here. During editing, invoke `tools/cargo-cached fmt --all -- --check`
directly and narrow linting with `tools/cargo-cached clippy --locked -p CRATE --all-targets -- -D warnings`
when that is the feedback needed; these avoid building the core-dependent `xtask` executable first.
The finished-work quick tier still checks the whole workspace.

The runner overlaps test binaries. A
[nextest](https://nexte.st/docs/design/why-process-per-test/) trial must compare warm execution
against `cargo xtask test --quick` and the full test command, retain the `#[slow]` selection and a
separate doctest step, and account for its process-per-test startup and repeated initialization.
It offers global scheduling and resource groups, but a speed gain here is unmeasured. Likewise,
the binaries each default to libtest's CPU-count thread budget and can have Rayon workers;
benchmark `RUST_TEST_THREADS` limits against total wall time before changing concurrency defaults.
Do not increase the rendered pool or parallelize timing components to improve a check's figure.

An asynchronous answer may be ready on its first poll. Waiter-limit tests accept that or a pending
answer followed by explicit owner synchronization; the error and waiter-count assertions are the
same. Requiring the first poll to be pending fails depending on scheduling. Only a request
deliberately held by a gate has that guarantee; sleeps and automatic retries do not prove it.

Keep the dev profile's opt-level 1 and dependencies without debug info, whose measurements are
above. A workspace `profile.dev.debug="line-tables-only"` experiment can test whether less
debug information reduces compilation, linking and target size, at the cost of debugger variable
inspection. Compare a fresh test build and a one-function core edit before adopting it. Cargo
`--timings` separates build-script, compiler and codegen costs; changing linkers or splitting
crates needs that evidence first. A toolchain update needs the full current correctness checks,
not just a build-time comparison.

### How `check` runs the tests

`check` runs the repository and dependency-policy checks and formatting beside Clippy and the test
build. They build nothing and take a second or two; formatting runs each package's
`cargo fmt --check` at once, since one `cargo fmt --all` formats every target in one
single-threaded `rustfmt`. A failure among them that has already come when the tests are built
ends the check before the tests run; otherwise they are waited for after the tests. `check` and
`test` build every test binary through one `cargo test --no-run`, then run all of them at once,
each as its own process in its package's directory as Cargo runs it, and print one line per binary
with its elapsed time and a failing binary's whole output after the rest. `cargo test` runs its
binaries one after another, so a workspace run takes the sum of every binary's time; run at once,
the slowest binary bounds it. Each binary runs half as many tests at once as the host has cores,
rounded up, unless `RUST_TEST_THREADS` says otherwise: with libtest's one per core, the two largest
binaries alone have more threads than the host has cores, and spend as long in the kernel as in
their own code; rounded down, a three-core host such as the hosted macOS runner would run each
binary's tests one at a time.
Outside a quick run the doctests run beside the test binaries, through Cargo, as one more line:
rustdoc reads every library to find them, minutes on a small host, while the largest binaries leave
cores idle.

A test marked `#[slow]`, the attribute `luxforge-test-macros` exports, is a slow test: one that
takes 100 ms or more in the dev profile, measured in its binary's ordinary run on the owner's M4, such as an exhaustive sweep, a
GPU stack held against the reference, or a whole job run end to end. The quick tier keeps the
rest: about nine tests in ten, most of them a few milliseconds each. `check --quick` and `test --quick` list each binary's tests, skip the
slow ones by exact name, leave out the doctests and say how many tests they left out; without
`--quick` slow tests and doctests run; native watcher delivery is selected by its separate gate. The attribute changes nothing in the test; the listing is libtest's
JSON one, which gives each test's source file and the line of its name, and the mark is read from
the attributes above that line. The runner reads each listing once and indexes the marks in each
file by line. A missing source location or a discovered count that disagrees with libtest's final
count fails the run. The JSON format needs `RUSTC_BOOTSTRAP=1` on the pinned toolchain. In a
`macro_rules!` body, write the attribute's whole path, `#[luxforge_test_macros::slow]`, since a
bare one resolves where the macro is used. `luxforge-test-macros` depends on no crate, which the
repository check enforces, so every crate's tests may name it, even those of crates that may name
no other workspace crate. The quick tier runs `check --quick`, every other tier the ordinary
`check`, and CI the ordinary `check` without Clippy, which its release lanes run; each plus the
native watcher gate. The repository check refuses a function named `slow_…`, since `check` reads
only the attribute as a mark. Mark a new test `#[slow]` when it reaches that bound, after making it as cheap as what it proves
allows. To read every test's time in a binary, run it with libtest's unstable timing report, as a
diagnostic: `RUSTC_BOOTSTRAP=1 BINARY -Z unstable-options --format json --report-time` in the
package directory. A slow test runs by hand like any other: plain `cargo test` leaves
nothing out. The field-patch conformance test is one:
`editor-acceptance` runs the same suite in release in a quarter of the time.

### Native watcher gate

`cargo xtask test --native-watchers` selects only own-name `native_watch_` tests and runs their binaries
one at a time after their build, separately from ordinary test execution. It fails if no native
tests are available or any selected test fails or is ignored. `--quick` and `--native-watchers`
are mutually exclusive. Ordinary `check` and `test` exclude these tests and report their counts; binaries with no selected ordinary tests say `SKIP`. Real delivery tests also carry `#[slow]`. Direct Cargo tests retain their ordinary selection behavior.

Ordinary tests keep watcher event interpretation, bounded delivery and core owner/index-lane
invariants over real scratch files with fixture-owned injected notifications and cursors. Quick
keeps the cheap checks; injected journeys taking 100 ms or more retain `#[slow]`. The
native gate retains real OS notification delivery, watch removal, replay and core automatic
updates and interrupted-read recovery. Both share one hang bound. See the
[watcher verification contract](watcher-verification.md).

Run quick and the native gate for watcher changes. Non-quick verification tiers record
`native-watchers` as a required component after ordinary checks; hosted checks, tag builds and
local release initiation require it too. A quick pass never qualifies native delivery, and an
isolated retry never qualifies a failed native gate. Hosted OS-event evidence is not native GPU
or desktop evidence. Platform qualification remains explicit when it has not run.

### Tests skip the disk flush

Every durable write in the core, the catalog's commits aside, makes its bytes durable through one
function, `atomic_file::flush`: `sync_all`, which on macOS is `F_FULLFSYNC`, a flush of the drive's
own cache that the whole host queues for. The catalog commits with `synchronous=FULL`. Test builds
skip both through `luxforge-core`'s `test-skip-disk-flush` feature (the catalog commits with
`synchronous=OFF`); every other step of a durable write, the temporary file, the rename and the
locks, still runs, and no test can observe a flush. With the flush, `luxforge-core`'s unit tests
take 3.8 s on their own while using about three cores, waiting on the drive; without it, 1.8 to
2.0 s.

Only `[dev-dependencies]` tables turn the feature on: every other crate that depends on the core
names it again there with the feature. The core's own unit tests skip the flush as a test build
(`cfg(test)`), not through a dev-dependency on the core itself, which would hold their compile, the
longest of the test build, until the library's was done; its integration tests have the feature in
a workspace run, where the other crates' dev-dependencies turn it on. Cargo turns on a dev-dependency's features
only when it builds tests, so `cargo build`, `cargo xtask develop`, `build --release`, `package` and
`verify`'s release build never have it, while `cargo test` and `clippy --all-targets` do, and so does
anything they link in the same run: `target/debug/luxforge-json`, which the CLI's integration tests
run, is the flush-skipping build until something else rebuilds it. `check-repository` holds this with
two rules: `disk-flush-only-in-tests` refuses the feature in any normal, build or workspace
dependency, and `one-disk-flush` refuses `sync_all`, `sync_data` and the feature's name anywhere in
the crates' production code outside `atomic_file.rs`.

The cost is one more compile of the core after a core edit: `cargo xtask` builds `xtask` against the
core without the feature and the tests build it with the feature. On
the owner's M4 a one-line edit recompiles the core incrementally in about 2 s.

### Tests that do not depend on host load

The workspace's tests run in parallel, beside other builds and test runs on a shared host, so a test
passes or fails the same way however loaded that host is:

- **No shared mutable state between tests.** A test reads only figures it owns: its own render
  context, registry, catalog, queue or pipeline, never a process-wide counter another test also
  moves.
- **Order comes from gates and channels, never from sleeping for long enough.** Work a test needs
  held — a render, a job, a test server's answer — passes a
  `luxforge_testbase::Gate` the test shut; the test waits for the work to reach it
  (`Gate::wait_reached`), acts while it is held, then opens it. A scoped caller releases its worker
  gate on unwinding before the scope joins that caller, so an assertion failure cannot leave the
  test hung. What a test cannot be told about,
  such as a job status read through the API, it polls through `luxforge_testbase::wait_until` or
  `wait_for`.
- **A deadline only bounds a hang.** Every wait fails naming what never happened after the one hang
  bound, `luxforge_testbase::HANG` (two minutes); no test outside the timing tier asserts how fast
  anything happened. A step that legitimately outlasts it on a slow host, such as a job over a
  photograph above 128 megapixels on a three-core runner, waits through `wait_for_within` with a
  multiple of `HANG`.

The macOS library tests use real scratch disk images for offline-volume and relinking checks.
Their `hdiutil` operations retry within that same hang bound when the disk-image service refuses
them, then still wait for the kernel's mount table to show the transition. A persistent command
failure reports its exit status, stdout and stderr; it never skips the volume checks.

The native watcher tests report the root's received events when a wait reaches the hang bound.
Their overflow assertions check the first `CaughtUp` boundary within the drained events: a single
poll can also receive live changes after it, so recovery need not be the last event in that poll.
The host's notification service can itself stop delivering changes within the hang bound under
load. An isolated retry does not qualify the aggregate run; keep the failure and its received
events as evidence, rather than extending the deadline or treating the test as passed.

The GPU spatial-plan replacement test waits for full adoption across scratch-pool and kept-plane
retirements, checking each budget fallback and then stable residency. Callback scheduling does
not guarantee that both replacements fit on the same attempt.

File-mutation fixtures that require a changed signature explicitly advance the scratch file's
modification time. Same-size writes within one filesystem clock tick can retain their timestamp;
the tests do not rely on sleeping long enough for it to advance.

`luxforge-testbase` holds the one gate and the one wait. It depends on no workspace crate, so the
core's own unit tests and the widget crate's can use it; a crate adapts it (a module that holds a
render at it, a helper that polls its own queue through `wait_until`) rather than writing a second
one, and the `test-waits` and `test-gates` rules below refuse one. It also holds the one
`Distribution`, a nearest-rank p50/p95 (`sorted[ceil(percent·n/100) − 1]`, always one of the
samples) that every timing figure is read from: the crates' own ignored timing tests print theirs
through it, and `xtask`'s timing tools write theirs through it. The `one-distribution` rule refuses
a second timing percentile or median definition. Auto's production image solver is an explicit
allowed home: it uses the same nearest rank by in-place selection within charged scratch and
cannot depend on test tooling. Its measurement and fitting tools still use `Distribution`.

The core holds its own work at a gate through crate-private, `cfg(test)` hooks. A test outside the
core that needs core work held reaches it through `luxforge-core`'s `test-holds` feature, which
only `[dev-dependencies]` turn on, like the disk-flush skip above (`test-holds-only-in-tests`
refuses it in any normal, build or workspace dependency). It has one hold:
`OwnerHandle::hold_listings`, which holds every index listing under a folder at each folder it
walks while the gate is shut; the desktop's long-work tests hold a listing there while they read
the board. It also keeps a test's catalog off the host's mount table:
`OwnerHandle::read_no_host_mounts` has every owner later opened over a catalog read an empty one,
so a card another process mounts meanwhile is not listed into it. The core's disk-image tests
attach a browsable image with a `DCIM` folder of two photographs, which any catalog opened while
it is attached lists as a connected card, its listing running on the activity board; the desktop's
test editors (`testing::boot`) and its Select owner and loupe tests open theirs this way, all but
the one that checks the volumes the host has mounted.

Every Cargo that `xtask` starts to build drops the package variables `cargo run` set for `xtask`
itself, and the `OUT_DIR` it sets because `xtask-cli` has a build script. `ring`'s build script
reruns when `CARGO_MANIFEST_DIR`, `CARGO_PKG_NAME` or `OUT_DIR` changes, so a
build inheriting them would rebuild `ring`, `rustls`, `luxforge-core` and everything above them
after any build started from a shell, and the next shell build would rebuild them back. Without
them, builds from `cargo xtask`, `verify` and a shell share their artifacts.

### Verification tiers

`verify` runs a tier of the commands above and writes one summary. Each tier includes the ones below
it; the tiers above `quick` run ordinary `check` plus the required native watcher gate in place
of the quick subset:

| Tier | What it runs |
| --- | --- |
| `quick` | `check --quick`: ordinary checks and tests, excluding native watcher delivery, [slow tests](#how-check-runs-the-tests) and the doctests. It builds nothing in release and launches no editor |
| `rendered` | ordinary `check`, the required `native-watchers` gate, `editor-acceptance` and every checkout smoke scenario but `visibility-monitoring`, including the macOS-only `hidden-analysis`, `detail`, `detail-fit`, `detail-zoom`, `zoom`, `presets`, `copy-settings` (mixed-kind white balance with a RAW `--source`), `export`, `settings`, `settings-agents`, `module-layout`, `mcp`, `usage`, `theme`, `gallery`, `controls`, `capabilities`, `performance`, `curve`, `lens-perspective`, `no-gpu-render`, `select`, `select-introduction`, `resolve-missing`, the macOS-only `develop-picks`, `connected-camera`, `filmstrip` (its RAW steps pending without `--source`), `hdr-merge`, `hdr-merge-view`, `panorama-merge`, `loupe`, the three viewport scenarios and the six `mask-*` ones, through a bounded pool |
| `timing` | ordinary `check`, the required `native-watchers` gate, `editor-acceptance`, then `editor-performance`, `editor-latency` and `measure`, in that order, serially, after everything else in the tier and behind the host-wide timing lock |
| `full` | rendered plus the macOS-only `visibility-monitoring` scenario in its pool, then `gpu-qualification`, the release gate, alone, given `--manifest` when the run has one, plus timing plus `hardening`, plus, with `--manifest FILE`, a `smoke --scenario raw-editor` run per manifest source (`raw-editor-<id>`), the owner-supplied authentic RAW tests via `raw-authentic`, a `smoke --scenario raw-panel`, a `smoke --scenario look`, a `smoke --scenario raw-detail` and a `smoke --scenario raw-corrections` run per manifest source and one `smoke --scenario performance` run over the first manifest source; its timing part adds an `editor-latency --mode corrections` run per manifest source (`editor-latency-corrections-<id>`) |

When to run each tier is in [when to verify](#when-to-verify). `hardening` needs only `--binary` and
runs in `full` whether or not a manifest is given. Without a manifest, `full` lists `raw-editor` and
`raw-authentic` as `skipped` with the reason `no --manifest`, and adds no per-source `raw-editor`,
`raw-panel`, `look`, `raw-detail`, `raw-corrections` or RAW `performance` components and no RAW Corrections latency at all, since there is no source to run them over.
`verify` reads the manifest through the one RAW manifest reader, so a manifest the `raw-editor`
scenario would refuse is refused before anything runs. `raw-authentic` runs the
`#[ignore]`d authentic-file tests in `luxforge-raw`'s `real_files` and the `raw::` module of
`luxforge-cli`'s `json_cli` (the ones that need only `LUXFORGE_RAW_OWNER_DIR`, not `real_files`'s
separate CC0-fixture test) with that variable pointed at the directory the manifest's own sources live in.

A skip is never a pass: a tier with any component `skipped`, `incomplete` (it ran and exited with the
incomplete code, as the release gate does without a source it lists or an adapter) or `not_run`, and
nothing failed outright, is `incomplete` rather than `passed`, naming which components and why in the headline and
in `summary.json`'s `incomplete` list, and its process exits with its own code (currently `3`),
distinct from `0` (passed) and the ordinary-failure exit code a real component failure uses.

Above `quick`, the command builds `luxforge-app`, `luxforge-cli` (for `luxforge-ctl` and `luxforge-mcp`, which the `usage`, `settings-agents` and `mcp` scenarios run against a live session) and `xtask` once in release, then runs each component as a child
process of the release `xtask` executable with its console output in `<out>/<component>/console.log`
and its own evidence in `<out>/<component>/run/`. `--binary PATH` is forwarded to every component
that takes one; without it the executable just built is passed explicitly, so every component
measures the same file. The rendered and timing tiers run `generate-fixtures` first when any
generated fixture — 24 MP, 60 MP, hue-wheel, presence, range, tone-ramp or grain — is missing. A component is
given twenty minutes of wall-clock time, the release gate three hours, before it is killed and
recorded as `timed_out`; this includes compilation, so a timeout alone does not establish a hung
test or a lack of progress. `quick` builds nothing up front: its one component, `check --quick`,
builds what it tests, runs as a child of the
`xtask` executable running `verify`, and its summary names no editor binary.

The rendered scenarios are the one block that overlaps: they run through a bounded pool, three at a
time by default and `--jobs N` otherwise, with `--jobs 1` as the serial run through the same path.
Each scenario is already a separate child process with its own output directory, catalog and evidence
directory; that every component's directory is its own is checked before anything starts. Scenarios
are started in the fixed list order and each result is stored at its own place in that list, so the
summary reads in list order however the completions interleave, and each one records the second of
the run it started at beside its elapsed time. `check` and `editor-acceptance` run first and
serially, and the summary carries the pool's wall clock against the sum of the scenarios' own elapsed
times.

Timing components never overlap, with each other or with anything else on the machine. Before the
first one starts, `verify` takes a host-wide lock — `luxforge-timing.lock` in the OS temporary
directory, holding the pid, treated as stale only once that pid is no longer alive — and releases it
at the end of the run, including on failure. `measure`, `editor-latency` and `editor-performance`
take the same lock when run by hand, so an ad hoc timing run and a `verify` timing tier
refuse each other. A run that cannot have the lock refuses rather than measuring: it exits non-zero
naming the live pid, and its summary records `refused: another timing run (pid N) is alive` with
nothing run.

A figure is only as good as the host was. `verify` reads the one-minute load average immediately
before each timing component and records it beside that component and its timing rows, along with the
threshold of 8.0 — the baselines in the [performance plan](../specs/performance.md) are taken at
loads between 2.3 and 5.7 on this fourteen-core host. Every timing summary states the threshold and the
load, on either side of it. When a component started above the threshold, all of its timing rows and
target verdicts are marked `unreliable` instead of `pass` or `miss`: the measured figure, its sample
count and the load are all still recorded, but the target is unanswered rather than met or missed,
and the summary header names the component. Load never fails the run by itself. Every tool that
records a load-dependent figure of its own (`editor-latency --mode paint`, `mask-range`'s stroke
latency, and `verify`'s rows and verdicts) records it through one rule and one shape,
`{"load_average_1m","load_threshold","reliability"}`, with `reliability` either `reliable` or
`unreliable`; a host that cannot report its load records a null load, marked `reliable`.

Every timing tool writes its figures in one shape, a `rows` array of
`{"metric","unit","distribution"}` in its own report: `editor-performance`'s `result.json`,
`editor-latency`'s `latency.json` in every mode (its GPU counters included) and
`resources.json`, `measure`'s `measurements.json` (`<workload>.<figure>` and `idle.<figure>`),
and `mask-range`'s `stroke_latency`. A distribution is
`{"count","p50","p95","min","max","samples"}` over the one nearest-rank `Distribution`; a single
observation (a one-shot core step, an idle window, frames per second, a GPU counter) is a
one-sample distribution, and a metric the run never reached has a `null` distribution.

The console shows only the Markdown table. `<out>/summary.json` and `<out>/summary.md` hold, per
component in plan order, its status, start offset, elapsed time, exit code, first failure line,
artifact paths and how many editor processes it started, then the p50/p95 timing rows of the timing
tier — every row of every timing component's report, read by one loop — with their source file,
sample count, load and reliability, and each provisional performance target, read from its row, with
its measured figure and a `pass`, `miss`, `unreliable` or `not_measured` verdict. Both
files are rewritten after every component, from whichever worker finished it, so a partial run still
reports what it has; components that never ran are `not_run`. The process exits non-zero and names
the components either way: an ordinary failure when any component failed or timed out, and the
`incomplete` exit code (above) when nothing failed but some component was `skipped` or `not_run`.

The command never opens a frame. Read a capture as an image only for a failed scenario or a design
review.

Every run's `summary.json` records each component's elapsed time; read a tier's cost there. With
nothing to rebuild, `quick` takes about 6 s on the owner's M4. The core's and the desktop's
library test binaries bound it.

### Rendered scenario cost: why every scenario stays in `rendered`

Per-scenario elapsed time comes from each run's own `summary.json`, and `verify --tier rendered --output NEW_DIR` (`--jobs 1` for serial figures) reproduces it. A scenario is one editor launch and costs one to two seconds, so against a rendered tier that stays under two minutes no single one is a material share of it. Every scenario that a checkout can open therefore stays in `rendered` but `visibility-monitoring`, whose nine 30-second observations hold its editor for about five minutes, longer than the rest of the pool together: `full` runs it, beside the release gate, which can take hours. `full` otherwise adds the timing tier, `hardening` and, with `--manifest`, the RAW components: `raw-authentic`, a `raw-editor`, `raw-panel`, `look`, `raw-detail`, `raw-corrections` and Corrections latency run per manifest source, and one RAW `performance` run. Two scenarios cost more because they wait in real time, and stay because nothing else in `rendered` checks what they do: `zoom` (two launches with three one-second idle waits each) is the only rendered check of the percentage zooms, and `performance` (the sampler needs real seconds to fill its window and to prove itself asleep) is the only rendered check of the Performance section and of its sampler's gating. `usage` is three short launches, about 9 s in all, and stays because it is the only rendered check of usage statistics across launches and through delivery; its script moves the statistics clock forward rather than waiting ten real minutes. The summary records the load average for timing components only. The Performance scenario has a 75-second process ceiling around the editor's 60-second script deadline, allowing its full 60 MP render and fixed sampler windows to report a result. Its checks validate sampled state and completion; latency measurements use the timing tier's quiet-host conditions. External memory comparisons use observation intervals wholly before and after each app sample, excluding calls that overlap it; the complete intervals must stay within 1,000 ms, with an 8 MiB memory slack.

## Extended camera corpus

This optional path needs Python 3.10+, AWS CLI v2 (CI pins 2.35.16), the Rust
toolchain above and private R2 access. It reads the checked-in
[manifest](../../fixtures/sample-corpus.json); it does not use the upstream site
during tests. The [design](../design/sample-corpus.md) records device coverage,
qualification limits, resource bounds and credential expiry dates.

Copy `.env.example` to ignored `.env`, set the account/bucket and S3 keypair,
and run `chmod 600 .env`. Read-only keys in `R2_READ_ACCESS_KEY_ID` and
`R2_READ_SECRET_ACCESS_KEY` are preferred for sync/test; only publication uses
the separate writer. Process `R2_*` variables override the file. The parser
reads literal values and never evaluates shell expressions.

```sh
# Inventory and a selected regression; downloads are cleaned after each chunk.
python3 tools/sample_corpus.py inventory
python3 tools/sample_corpus.py test --group canon --cleanup --output artifacts/corpus-canon

# Keep a selected local cache, then run without network access.
python3 tools/sample_corpus.py sync --group nikon --qualified-only
python3 tools/sample_corpus.py test --group nikon --qualified-only --offline --output artifacts/corpus-nikon

# Remove only selected, verified files from the tool-owned cache.
python3 tools/sample_corpus.py clean --group nikon --qualified-only

# Full extended run, bounded transfers and serial processing within chunks.
python3 tools/sample_corpus.py test --chunk-size 8 --chunk-mib 1024 --transfer-jobs 2 --cleanup --output artifacts/corpus-full
```

`--group` can repeat: `canon`, `nikon`, `sony`, `fujifilm`, `panasonic`,
`olympus`, `omsystem`, `pentax`, `leica`, `ricoh`, `dji`, `samsung` or `phones`.
`--shard 0/4` selects a deterministic quarter of source hashes (indices 0–3).
`--qualified-only` includes both full qualified and mosaic-only references;
`--strict-development` additionally requires the M4 reference development
hashes. The full 341-file strict M4 repeat passes in about 11 minutes.
`mosaic_sha256` covers little-endian u16 source samples (interleaved for RGB);
monochrome second developments repeat unity gains after verifying that changed
white balance is refused. Linux uses portable metadata, integer and numeric checks. A candidate
decode or refusal remains unqualified, even when the command succeeds. To
require the entire target list to have samples and every selected test file to
have a frozen expectation, use `--require-complete`; the current acquisition
gaps make it fail even for a qualified-only test selection.

The default cache is `private/sample-corpus/cache`; choose `--cache DIRECTORY`
to isolate concurrent runs. A marker identifies tool-owned caches; foreign
nonempty directories and symlinks are refused. `--cleanup` removes only files
created by that invocation, preserving any already cached files. `clean`
removes selected cache entries only after verifying all their hashes. It never
deletes originals outside the cache or reports. A new output directory is
required for each test; it holds the exact input list, qualifier results, logs,
manifest hash, elapsed time and qualification/failure classifications.

Tests automatically build the release `qualify_profiles` example unless
`--qualifier PATH` supplies an existing binary. Ordinary repository checks do
not download samples. Offline controller tests are:

```sh
python3 -m unittest discover -s tools -p 'test_sample_corpus.py' -v
```

For maintainers adding licensed samples, review
`fixtures/sample-corpus-targets.json`, fetch the raw.pixls.us JSON index into an
ignored directory and rebuild the provenance manifest. Preserve reviewed
expectations with `--previous`; newly discovered files remain candidates.

```sh
python3 tools/build_sample_manifest.py --index private/sample-corpus/raw-pixls-index.json --previous fixtures/sample-corpus.json
python3 tools/sample_corpus.py publish --transfer-jobs 4 --cleanup
python3 tools/sample_corpus.py publish-index --transfer-jobs 4
```

The builder bounds HEAD requests and pins exact sizes. `mirror` downloads from
the pinned upstream URLs without R2; `publish` downloads/reuses verified cache
files and uploads immutable R2 objects, optionally reusing hash-matched
originals from repeated `--source-dir DIRECTORY`. Existing remote objects must
match size and SHA metadata and are never overwritten. `publish-index` verifies
the full manifest's remote object metadata and archives the immutable manifest;
`verify-remote` checks selected object metadata. Actual `sync`/`test` reads also
verify every object's bytes against SHA-256.

The [weekly/manual workflow](../../.github/workflows/sample-corpus.yml) uses only
GitHub's encrypted reader secrets and `R2_ACCOUNT_ID` repository variable. Its
Monday 04:23 UTC schedule activates on the default branch, runs four shards
with at most two jobs concurrently, limits each job to 30 minutes and retains
reports for 14 days. It receives no publishing credential and has no
pull-request trigger. Shards share a pinned dependency-only Cargo cache keyed
by the Rust/build environment and native compiler. Source edits rebuild the
qualifier without discarding unchanged dependencies; manifest changes can
restore earlier dependencies. This release-only lane saves compiled dependencies
even if corpus transfer or qualification fails. Photographs and R2 credentials
are outside the cached paths. Successful hosted corpus throughput and warm-cache
savings remain unmeasured; the strict 132-reference M4 adapter run takes about five minutes.

## Running the application

`cargo xtask develop` starts the editor. It owns the catalog (`--catalog FILE`, defaulting to the platform configuration directory), offers native Open with Cmd+O or Ctrl+O and starts an authenticated loopback JSON service. `--data-root DIR` isolates config, data and log paths. Every launch writes a bounded diagnostics log, `events.jsonl` (at most 16,384 events: the launch's first 256 and its newest, [below](#rendered-evidence)), to the platform log directory — `~/Library/Logs/Luxforge` on macOS, `DIR/logs` under `--data-root` — keeping the launch before it as `events.previous.jsonl`; an evidence run writes its log into its evidence directory instead. The application also accepts `--window-size W H` (320 to 4096 logical), `--developer`, `--disable-module MODULE_ID`, `--proof-endpoint URL` (registers the developer capability proof against that endpoint; refused without developer mode), `--hidden-window`, `--evidence-dir NEW_DIR`, `--evidence-script FILE`, `--evidence-gpu-identity`, `--no-gpu-render` and `--software-adapter`, and `--gpu-adapters` on its own. `--hidden-window` creates the window invisible: it owns a real surface and renders and captures through it exactly as a visible window does, but the window server never places it on screen. `--evidence-gpu-identity` is a test hook for the GPU preview stage, refused without `--evidence-dir`: the run draws its photograph at Fit through the photo surface's GPU stage with the identity program, over a boundary held off the UI thread from the frame on screen, which stays the fallback, and a capture waits for that draw ([GPU previews](../design/gpu-preview.md#where-the-code-lives)). Every automated editor launch the harness makes passes it; `develop` in either mode never does. `--no-gpu-render` refuses the photo surface's GPU stage for the launch, before the window opens, as a machine whose graphics adapter cannot run the stage does: the stage's capability check answers unavailable, the desktop hands it no plan and asks for no boundary, every frame is drawn on the CPU — a drag's ticks by the CPU proxy, the picture at rest by the reference renderer ([the CPU proxy](../design/instant-preview.md#the-cpu-proxy-a-session-without-a-gpu)) — each captured frame records the drawing path `cpu` with `plan_fallback` `no-adapter` and `state.surface.gpu.stage` `{"state": "no-adapter", "refused": true}`, the status bar says `Reference renderer` beside its render slot, at rest as well as during a gesture, and every client's `session.state` reports `renderer` as `{"record": "reference", "reason": "no-adapter"}` ([GPU-first](../design/gpu-first.md#the-contract)). It is read once at launch, in any mode, and is neither a preference nor a session field; the window itself is still drawn by the adapter, and the `no-gpu-render` scenario runs it. On a host whose only adapter is a software one (lavapipe, WARP) the GPU stage is refused the same way, since the software adapter is not adopted; `--software-adapter` draws through it for that launch, and the session and the status bar name it. `--gpu-adapters` prints the graphics adapters wgpu offers the renderer, among the backends `WGPU_BACKEND` names or all of them, one JSON object a line with each one's backend, name, device type (`Cpu` for a software rasterizer such as Mesa's lavapipe), vendor, device and driver, and exits before any window, catalog or log opens; `cargo xtask doctor` lists them through it once a release editor is built. `--developer` forces developer mode on for the launch, whatever the Developer mode flag in Settings says (on by default in debug builds): it lists proof and diagnostic modules, which are hidden by default so the workspace stays a photo editor, and the proof flags. The desktop reads its launch flags once, from the run's preferences, before it assembles the registry; an evidence run keeps its preferences inside its evidence directory, so no automated launch reads the person's flags ([settings and flags](../design/settings-and-flags.md)). `--disable-module MODULE_ID` registers that built-in as unavailable, keeping its effect identities readable so a stack that uses it reports the unavailable effect instead of rendering without it; an unknown identity is a startup error. Evidence mode is the same editor driven by the harness: each `--open` goes through the ordinary import call into a catalog created inside the new evidence directory, a window frame is captured after each outcome, the script's steps then run with a frame each, and the run exits after writing its results. Manual Open is disabled during collection, and `--open` may repeat only with `--evidence-dir`.

The headless owner, `luxforge-json`, reads one JSON request per line. It is the `luxforge-cli` crate's binary, which builds without the GUI stack: `cargo xtask build [--release]` builds it with the editor, and `cargo build --release --locked -p luxforge-cli` builds it alone.

```sh
target/release/luxforge-json --catalog /path/to/catalog.sqlite < requests.jsonl
```

Start with `schema.list`. Request shapes and live-session behavior are in the [user guide](../user-guide.md). `--data-root DIR` puts module settings, grants and installed resources under that root instead of the platform directories, `--secret-store memory` keeps module secrets for the process only instead of the platform store, `--permission-authority` lets this client grant module consent (an explicit local setup step; without it `module.permission.grant` is `forbidden`), `--developer` serves the test modules, the pixel and controls proofs, as the desktop's developer mode does, though `luxforge-json` reads no flag and is never in developer mode without it, and `--proof-endpoint URL`, which needs `--developer`, registers the capability proof module. The desktop's own client always has that authority; an evidence run keeps module state inside its evidence directory with an in-memory secret store, so no automated run touches the person's configuration or login keychain. Only one process owns a catalog at a time; a second instance exits with an explanatory error. To drive a catalog the desktop already owns, use the same crate's `luxforge-ctl`, a client of the desktop's live session that never starts an owner of its own ([user guide](../user-guide.md#the-live-session-command-line)); its tests are `tools/cargo-cached test -p luxforge-cli live_session_client`, `luxforge_ctl_commands` and `live_session_process`. A test that serves a loopback session fails on a host that forbids loopback listening, as some sandboxes do, unless the run declares that host with `LUXFORGE_NO_LOOPBACK=1`, when it is skipped and prints why: a skipped check is never a silent pass. Diagnostics go to stderr, or to isolated logs under an explicit data root, never to protocol stdout. Editor mode writes only the catalog, a temporary live-session file beside it and that session's entry in the registry of running sessions (`live-sessions/` in the configuration directory); the source original is never written.

On macOS, `develop --background` builds the selected profile and runs a temporary copy in an `LSBackgroundOnly` app bundle with the shared `--hidden-window` arguments, preventing desktop activation and keeping background usage collection suppressed unless evidence explicitly supplies a test receiver. Use an isolated catalog or `--evidence-dir NEW_DIR` for automated checks. The live API and native GPU renderer remain available; this mode is for API and capture work, not keyboard, mouse or native-dialog checks. The bundle is removed after exit, and the original executable and packaged app are untouched. Restricted tool environments must permit macOS LaunchServices/window-server IPC: a background process can otherwise stall before image work, with only startup/open-request events and idle source/catalog workers. Retry with the required host access rather than activating the window. Ordinary `develop` remains an interactive launch. `--background` fails explicitly on other platforms.

### A local update feed

A development build reports updates as `unavailable` with `development-build` and never contacts the feed. To try the [Linux payload updater](../design/auto-update.md#linux-the-payload-updater) by hand, a debug build on Linux reads two environment variables, and only when both are set and valid:

- `LUXFORGE_UPDATE_DEV_FEED`: a feed base URL ending in `/`, such as `http://127.0.0.1:8123/updates/`. It may be `http` on this machine or `https` anywhere. The updater reads `<base>TARGET/appcast.xml`, where `TARGET` is `linux-x86_64` or `linux-arm64` as the payload's `build.json` names it.
- `LUXFORGE_UPDATE_DEV_KEY`: the base64 public key the feed's archives are signed with.

The payload must look like a release one. Copy the debug `luxforge` into a directory with a `build.json` naming a `version`, a `build_number` and the host's target, `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`, and run it from there; a binary without one stays unavailable. Hidden, evidence and test-receiver launches ignore the variables, and release builds and other platforms never read them, so a release build only ever uses the feed and key it was compiled with.

To serve a feed as the API does, write one with `cargo xtask update-feed --deploy NEW_FILE.tar`, install it with `services/usage-statistics/install-feeds.py STORE`, and run the usage statistics ingress with `LUXFORGE_INGEST_UPDATES_DIR=STORE/current`; the feeds are then at `http://LISTEN/v1/updates/linux-x86_64/appcast.xml` and `…/linux-arm64/appcast.xml` ([publishing and serving the feeds](../design/auto-update.md#publishing-and-serving-the-feeds)).

### The macOS update journey

`cargo xtask update-journey --output NEW` updates a macOS bundle end to end through [Sparkle](../design/auto-update.md#macos-sparkle), on macOS only, and takes a few minutes the first time while it builds. It builds the editor and `luxforge-ctl` with a release version into `target/update-journey/`, fetches the pinned Sparkle, and makes two background-only bundles of the same editor, builds 1 and 2, under the identifier `org.luxforge.update-journey`. Build 2 is zipped, signed with a throwaway Ed25519 key and served from a loopback appcast. Build 1 runs as a hidden evidence run that checks, takes the offer and installs; Sparkle replaces the bundle and relaunches it, and the journey asks the relaunch for `update.status` through `luxforge-ctl --catalog` and requires build 2.

Every launch keeps its files under `NEW/data`, which the bundles name in `LuxforgeUpdateJourneyRoot`, never in the person's catalog. A temporary self-signed identity lives in a keychain under `NEW/identity`, passed explicitly to `codesign`; `codesign` refuses it as untrusted, so the bundles are signed ad hoc and `summary.json` records the refusal. The login keychain, the default keychain and the search list are left alone, and the temporary keychain is deleted at the end. Cleanup also stops any journey process and removes Sparkle's defaults, caches and HTTP storage for the identifier.

`NEW/summary.json` records each stage, where the journey stopped if it did, the frontmost application sampled throughout (a journey app must never be frontmost) and the cleanup. Beside it are the feed server's `requests.log`, build 1's `evidence-1/`, `relaunched-status.json` and Sparkle's unified log in `sparkle-log.json`.

### Browsing the component gallery

Debug builds expose the title-bar **Developer** button automatically. To inspect the gallery in
an optimized build, run `cargo xtask develop --developer` (automated launches add `--background`).
Its page chooser and Previous/Next controls browse twenty-one pages; Back to editor or Escape returns.
The `gallery` smoke covers all 138 named widget states and the return to the unchanged editor via
the same view message as the button; the page is desktop view state, so the session's workspace
stays unchanged throughout.

## Rendered evidence

Smoke runs the built or packaged editor through a deterministic evidence sequence (repeated `--open`, evidence directory, fixed window size, bounded deadlines); there is no separate viewer, so the captured frame is the editor window with its sidebar. Every scenario is one row of the runner's table, which `cargo xtask smoke --list` prints with its launches and frame counts, what it opens and its window; generate the large fixtures first. Each launch has a plan: every frame it captures, in order, with the script step that produces it and what that frame must show. The script the launch runs and the number of frames it must capture are derived from the plan, and every frame of every scenario is checked against it before the scenario's own checks: its run identity, backend, renderer-readback provenance and state file; for a scripted frame, the step the editor recorded equal to the scripted one as its parser reads it back, listed in the run's script and log and `sent` unless the plan expects it refused; an input error exactly when the plan expects a refusal; then the step's own expectations, such as the commit it makes, the history label, a layer's payload or identity, a field's text, the draft, the sections expanded, what the Masks panel shows (the masks, the open mask, its components' names, modes and kinds, the selected row, the overlay control, its menu and the Brush section), the notices, the status line, workspace fields such as the canvas mode and the overlays, and the zoom. Each launch's `plan-checks.json` records what every step was checked against, and a failure names the step. What a plan cannot say, mostly what the pixels show, a scenario checks itself, and records through one recorder, `scenario::Checks`: each pixel claim is a comparison of two readings under a stated tolerance, recorded with both readings whether it holds or not, beside notes of what a frame shows, all written once as `<scenario>-checks.json`. Ignored `xtask` tests check a change to the plans or to how scripts are written: `SCRIPT_DUMP=DIR cargo test -p xtask dump_script -- --ignored` writes every launch's script and argument list as a launch writes them, every script and argument list `editor-latency` can write (its `--zoom` and `--moving-pan` included), and the argument list of every `measure` and `hardening` launch, to compare against the same dump from before the change (a row whose plans read more than its sources, such as `raw-editor`'s neutral point, is dumped over the placeholder its table plan names), and `SMOKE_RECORDED=DIR cargo test -p xtask mutations -- --ignored` (`DIR` absolute, since the test runs in `xtask/`; it fails when no run is found) replays each `DIR/smoke-<scenario>/run`, a supplied source given again as the one its first launch opened, with its plan's last step removed and with its first expected label changed, and fails unless each replay fails on the frame count and on the named step. Each run writes `result.json`, `app/events.jsonl`, `app/state.json`, `app/frame-*.png` (window-renderer readbacks, not OS screenshots), `subprocess.log` and `reproduce.md`; a scenario of several launches writes each one's evidence to its own directory and log instead, and `result.json` lists every editor process a run started under `launches`, with its command, its exit code and the adapter its last frame recorded (`adapter`), which is what `verify` counts. An editor's diagnostics log holds at most 16,384 events (`EVENT_CAP`, `crates/luxforge-app/src/diagnostics.rs`), written and flushed as each arrives: the launch's first 256, which say what the run opened, and then its newest. When the newest fill the rest, the oldest half of them go: the file is cut back to the first 256 and written again in place with one `diagnostics_truncated` record after them, `{"cap", "head", "dropped"}`, `dropped` counting every event let go between the two, then the newest kept. So a long session's log ends with what happened last, a few megabytes at most, and an evidence run whose log let events go fails exactly as one whose log could not be written does. Events the writer's queue refused are reported on stderr only. `smoke --verify-only RUN_DIR --output NEW_DIR` copies a recorded run, less the checks files its checks wrote, and runs the scenario's own code over the copy with each launch taken as the recorded one: the checks files it writes are that run's checks again, and `replay.json` is the verdict. The scenario comes from the run's `result.json` unless `--scenario` names it, and a `--source` run is given its source again. The `capabilities` scenario's endpoint record and secret scan are what the live run's own process saw, so a replay carries them from the recorded checks. Each frame records `surface_columns`, the physical x range of the photo surface derived from the editor's layout constants, `canvas_rect`, the canvas region between the panels and the bars as `[left, top, right, bottom]` physical pixels, which at a percentage zoom is exactly the scrollable the photograph pans in, `fit_rect`, the area Fit lays the photograph out in (a crop draft's, below its bar, while one is drawn), and `photo_rect`, the rectangle the canvas draws the photograph into, right and bottom exclusive and snapped as the photo surface snaps it, carried past the capture's edges by a percentage zoom and `null` when no photograph is drawn. Scenarios locate the photograph by `photo_rect` alone: `Frame::photo` requires it inside the capture and holding a drawn picture, `Frame::visible_photo` clips it to the canvas, and where a claim is about placement `Frame::photo_edges` ties it to the capture, the pixel just inside the middle of each edge drawn and the one just outside the canvas surface; the runner verifies fixture colors, Fit geometry and centering within `canvas_rect` alone, so the filmstrip's thumbnail of the photograph under the canvas is never measured as the picture, generation and state, backend, exit status and unchanged source hashes before writing `passed`; blank, stale or missing frames fail. The `render_ready` event marks the upload of the open request's preview raster, which is when a frame becomes capturable. A script step's `script_step` record is followed, once what the step waits for has happened, by one `script_step_settled` record naming the wait (`waited_for`, such as `preview`, `slider_draft` or `session`) and the outcome that ended it (`by`, such as `presented_photo`, `presented_draft`, `draft_refused` or `session_answered`); a refused step records `script_step_failed`. The desktop's seams report those outcomes as typed values (`app/outcome.rs`) that only the evidence driver reads, and the desktop builds an event only when it has a log to write it to: an evidence directory, `--data-root`, or stderr when either was asked for and the log could not be opened. Single-open evidence has a 25-second application deadline; multi-step evidence scripts have a 300-second application deadline for repeated full-photo and RAW evaluations. Ordinary smoke has a 35-second process deadline; the RAW editor journey has a 70-second process deadline and the Detail journeys have a 310-second process deadline. Detail functional quiet waits are 10 seconds. The macOS `visibility-monitoring` scenario has a 420-second deadline for its nine 30-second observations; capability notification qualification has a 160-second deadline for three held 20-second observations. Observation steps suspend evidence ticks and captures during the window. These are harness hang bounds, not interactive latency targets.

Each frame's `state.backend` names the adapter that drew the window as wgpu describes it: Iced's own name for it and its backend (`adapter`, `backend`), and the rest from an enumeration of that backend on the blocking pool, matched by backend and name: `device_type` (`Cpu` for a software rasterizer such as lavapipe, `IntegratedGpu` on the M4), `vendor`, `device`, `driver` and `driver_info`, each `null` when no enumerated adapter matched. The log records it once as the `backend` event, a capture waits for it, and a scenario run fails unless its last frame identified the adapter, which `result.json` records as `backend` and each launch as `launches[].adapter`. Each frame also records the session's renderer (`state.renderer`, `{record, reason}`, which every API client reads in `session.state`) and the photo surface's GPU stage (`state.surface.gpu.stage`, `{"state": "unchecked" | "available" | "no-adapter" | "device-lost", "refused": bool}`). The desktop reports the renderer to the owner whenever the stage's answer changes, logging `renderer_reported` with the renderer and the stage, or `renderer_report_failed` when the owner could not take it, and a capture waits while a report is on its way, so a frame's session names the renderer that drew it.

Each photograph handed to the display is logged once as `preview_displayed`, with its entry,
snapshot, source fingerprint, generation, draft revision and `dimensions`, the exact output stage's,
which is what picks, the percent-zoom box and the overlay cell grid map through. `path` is `gpu`
for a committed stack the GPU presents with no CPU render, whose `render_ms` is null, and `surface`
for a frame the CPU rendered: the reference renderer's exact frame, `reduced` when it was reduced to
the bounds of a view that draws it smaller, or, in a session without a GPU, a drag's CPU proxy
(`proxy`, with `proxy_approximate_reason`; [the CPU proxy](../design/instant-preview.md#the-cpu-proxy-a-session-without-a-gpu)).
`picture` says whose picture of the content is on screen (`gpu` or `reference`),
`approximate_white_balance` marks a drafted RAW white balance approximated on the developed planes,
and `reason` is `"zoom"` when the frame is a retained raster a zoom change needed rather than a
render. A CPU frame's `render_ms` is the preview worker's own time for the phase that produced
those pixels — the proxy build when that frame built it plus the render, or the exact render plus
the reduction — excluding the queue wait, source preparation and the hand-over, and for a `"zoom"`
frame the time recorded with that retained raster. It is the figure the status bar states as
`Approximate render · N ms` or `Exact render · N ms`; a frame the GPU draws is stated as
`GPU render · N ms` at rest or `GPU preview · N ms` in a gesture, with the interface thread's time
to draw it.

The photograph is drawn by a **photo surface** at every zoom: a shader primitive that owns its
wgpu texture, writes the raster it is given into that texture during the frame that draws it, and
recreates the texture only when the raster's dimensions change. At a percentage it is the whole
zoomed box inside the canvas's scrollable and hands the renderer only the part on screen, so the
render pass's viewport stays within the window whatever the zoom; wgpu refuses a viewport, or a
texture, larger than the device limit Iced requests, 8192 px a side. An exact render larger than
that — the 60 MP fixture is 10000 px wide — is held in a grid of textures, each carrying one extra
pixel on every side that has a neighbour, so the tiles meet without a seam. So `preview_displayed`
is emitted in the update that makes a raster the surface's source, once per raster, and carries
`"path": "surface"` to say so; the pixels are on screen in the redraw that update requests, with no
image-allocation round trip on the input path and no upload message to wait for. `state.json`
carries `surface: {view, raster, version, texture_writes, views}`: the session's zoom and pan, the
size of the raster on the surface, its version (the count of rasters handed over, so the version-th
`preview_displayed` is the one that put it there), how many rasters the surface has written into
its texture, and how many times the view has been built. A redraw of an unchanged raster writes
nothing, however often the view is rebuilt, and there is no upload step to time. The clipping overlay, the mask coverage and the
crop draft's input stage are drawn by the same surface from frames of their own, handed over in
the update that has them: `clipping_overlay` and `mask_overlay` are emitted in that update. For
ordinary photos with clipping enabled, capture waits for a GPU draw containing both the requested
photo identity and that request's assigned clipping frame version (`drawn_clipping_version`); if
the clipping version changes while a screenshot is in flight, capture retries. Empty, crop, gallery
and render-error captures do not wait for this pair. If clipping derivation or presentation fails,
the active script step is marked failed and the refusal frame is captured. Mask coverage still
settles a waiting step in its update, and the crop draft's open frame is drawn over its input
stage in the update that takes that stage up. `preview_exact_cancelled` records a reference job a newer request superseded, under its own generation and with `draft` when it was a crop draft's input stage, and
`clipping_overlay` carries `approximate` when the overlay was derived from a frame that approximates
a drafted RAW white balance. `preview_failed` records every failed preview of the displayed state,
with its entry and reason, and a scripted step waiting for the newest preview's pixels ends on it
and captures the failure. `preview_withdrawn` records a failed preview whose target was not the
picture on screen: that picture, named with the target, is taken off the surface with everything
derived from it, so `state.surface.raster` and `state.stack.displayed` are null until a frame of the
target renders, and `crop_draft_failed` records a draft whose input stage could not be rendered or was superseded before it rendered (`error_code: cancelled`, with that job's `generation` when it had one). A
crop draft's `state.crop.input_stage_loaded` says its input stage is on the surface. `state.json` carries `reference: {bounds, reduced, proxy,
proxy_approximate_reason}`, the bounds the view reduces the reference's frame to, whether the
texture on screen is smaller than its stage and whether it is a drag's CPU proxy, and `status_bar:
{message, render, fallback, gpu_ms, render_ms, render_approximate}`, what the bar drew and the
figure behind it. The `histogram`, `basic`, `large24` and `large60` scenarios check that every
`preview_displayed` of a CPU frame carries a finite `render_ms` below 5 s and that each captured
status bar states one of those figures in the editor's own wording, `Approximate render` exactly
when the frame on screen approximates a drafted RAW white balance, or a GPU frame's own figure.

### What editor-acceptance proves

`editor-acceptance` keeps only what `cargo test` cannot prove at the same layer: a chapter or step
exists only if no `cargo test` proves it at that layer. It holds five things, each driven through the
JSON method table with `OwnerHandle::call` as an independent client, against its own catalog inside
the run's output directory: the [field-patch conformance
suite](#the-field-patch-conformance-chapter) in release, [Basic's numerics on the photo fixture
against the independent reference](#the-basic-and-histogram-acceptance-chapter), the [placement of
Presence, the mixer, the vignette and grain](#the-field-patch-conformance-chapter), the [Tone curve's
placement, masked order and sample query](#the-field-patch-conformance-chapter) (`tone_curve`), and
a [masked catalog reopened through a fresh owner](#the-masking-acceptance-chapter). Everything the
core's own tests prove stays there: history order, the read-only preview, undo, redo and restore,
the orientation layer, the crop and reopen are `editor::history`, `editor::plan`,
`modules::crop`'s tests, the module and method discovery is the [descriptor
snapshot](#the-built-in-descriptor-snapshot) and the method table's, and the mask commands, their
refusals, a disabled maskable module and a missing or changed original are the `mask` test binary's,
the command family's own tests and the conformance suite. A new step here needs a property that only
a release build, an independent oracle, a second process lifetime or a fresh owner can show.

### The Basic and histogram acceptance chapter

`editor-acceptance` starts with a chapter that drives Basic and the histogram's numerics through
the JSON method table with `OwnerHandle::call`, exactly as an independent client reaches it, against
its own catalog inside the run's output directory. Its oracle is the independent f64 reference under
`crates/luxforge-reference/src/`, compiled into `xtask` through a `#[path]` module rather
than copied, so the acceptance journey and the core's own numerical tests check production against
one written-from-the-formulas implementation that production code can never import; the crop
sampler, the exact quarter turn and the histogram reduction the chapter compares against are written
in `xtask/src/basic_acceptance.rs` from the crop spec and the histogram contract, not taken from
`analysis::reduce`. Every result lands in `result.json` under `basic_and_histogram`, and any
mismatch fails the command.

The chapter covers Basic's numerics on the photo fixture: `edit.set-basic`
checked whole-raster against the f64 reference for one field and for the frozen unit order of all of
them, `analysis.request/read` on current, historical and drafted targets against an independent
reduction, cropped-population semantics, and mixed stacks (a straightened 10° crop against a stepwise
quantize-then-resample reference, and Basic
under an orientation layer). The host behaviour Basic shares
with every field-patch module is the
[field-patch conformance chapter](#the-field-patch-conformance-chapter)'s. Basic's ten fields in their
frozen order and the analysis methods' discovery are the descriptor snapshot's and
`luxforge_core::api::methods::tests::host_and_generated_methods_are_unique_complete_and_match_the_schema`'s.
The supersede and disconnect races, analysis sharing and one client's cancel of a shared job, and a
historical selection and its analysis staying attached through another client's commit are covered by
`luxforge_core::api::owner::tests::racing_requests_supersede_the_pending_job_and_withdrawal_releases_only_its_own_interest`,
`luxforge_core::api::owner::tests::two_clients_share_one_job_and_keep_independent_current_and_historical_results`
and `luxforge_core::api::owner::tests::historical_preview_stays_selected_during_another_clients_commit`
and are referenced rather than duplicated.

### The field-patch conformance chapter

Basic, the Tone curve (`luxforge.curve`), Detail, Presence, the colour mixer, Perspective, the
vignette, grain and the developer controls proof are one declarative field-patch module each, and the host behaviour they share is
proved once, for every module the built-in registry and the controls proof hold in that shape, by
one suite in `crates/luxforge-core/tests/modules/conformance/`. The suite finds the modules from
their descriptors — one effect, one `patch` action whose parameters are all fields with defaults (a
number, integer, boolean, enum, colour or curve), and the parameterless action the module reset
names — and derives every payload it sends from the declared field table, so a new field-patch
module is checked the day it is registered. It refuses to run when it does not recognise one of
the eight built-in ones or the controls proof, whose fields are the non-numeric kinds. The controls
proof's layer changes no pixel, so it is held to the in-process checks below and to compiling to
nothing and sharing the source allocation whatever it holds, not to the pixel consequences and the
journey through the method table. Every `patch: true` action of every registered module, `set-raw`
included, keeps the generic patch check's rules: an empty patch is filled with nothing, a declared
default alone is exactly that field, and a value its declaration refuses is refused by name. The
same function runs twice: as the core's `modules` integration test (`field_patch`) in the dev
profile, a [slow test](#how-check-runs-the-tests) the quick tier leaves out, and in release inside
`editor-acceptance`, which records what it returns under `field_patch_conformance` in `result.json`.
Each module runs against its own new catalog under the run's `field-patch-conformance` directory,
and a failure names the module, the step and the property that broke.

For each module the suite checks, in process: every neutral spelling of the payload (`{}`, every
field at its default, each field alone at its default and in another spelling of it, zero number
defaults written as `-0`) compiles to no units, is reported neutral and `Neutral`, renders the
source's own allocation and changes no byte on the linear path; each field moved alone and each
whole payload has exactly the consequences of the module's own neutrality rule; every field reads at
the edges of its declaration (both ends of a range and a whole maximum as a JSON integer, both
booleans, every option, black and white, a moved curve), while a value its declaration refuses (just
outside a range, the wrong JSON type, an undeclared option, a channel past 255, too many curve
points), a non-object payload, another effect's payload and an undeclared format are refused by name
without being rewritten; a patch plans a commit only for a non-neutral layer holding the canonical
payload, merges over the stored layer and updates it in place, is a no-op when it changes nothing
however it is spelled, drops a field set back to its default, and a reset keeps the layer and stores
`{}`; each field of every kind alone commits, is a no-op set again in any spelling, updates in place
and clears to `{}` at its default; two layers for one target refuse planning,
rendering and sampling by name; history labels follow the declared rules (one field by its value, a curve at its default by its reset, a
group's reset preset as `Reset <group>`, the module reset, a field count, none for an empty patch);
and a layer reports every field with its defaults filled and describes its moved fields in declared
order. Then, through the JSON method
table as independent clients: discovery (`module.list` serves the registry's descriptor, and
`schema.list` lists the patch's fields as optional in declared order, the reset with none, the mask
target exactly when the effect is maskable, and every host method the journey uses); a neutral first
set and a reset without a layer committing nothing; request refusals; `draft.begin`, `draft.set` and
`draft.cancel` leaving no entry, revision, event or open draft; a gesture committing exactly one
entry, labelled by the declared rule, storing the patch as sent and the canonical payload, and
rendering what its draft previewed; return-to-start and repeated values as no-ops; a retried request
deduplicated with no event and the same request id with other input a conflict; a whole patch
updating the one layer in place; for a maskable effect, one layer per mask target beside the global
one and two layers for one mask refused; group and module resets keeping the layer's identity; undo,
redo, a read-only preview and restore each returning the stack of the entry they name; `render.sample`
equal to the rendered raster, and `sample` equal to `render` on the byte path and on the RAW linear
path over the same pixels, at the corners, edge midpoints, centre and a 4 × 3 stride, through the
global and masked layers, an axis-aligned crop and a straightened, resampling crop; two clients (a
conflicted draft, a refused commit, a reapply keeping both fields, a historical selection surviving
another client's commit); the same catalog served with the module unavailable keeping every layer
readable and refusing sampling, analysis and a new edit by name; and a reopen returning the same
revision, entry, layer and mask identities, rows, pixels and analysis identity. The original's bytes
are unchanged throughout.

A module's descriptor is the [built-in descriptor snapshot](#the-built-in-descriptor-snapshot)'s.
The words its history labels use for each field, its numerics against its frozen reference and
its unique behaviour — Basic's neutral picker,
Presence's halos and tiling, the vignette's recentring against its frozen reference — stay in that
module's own tests under `crates/luxforge-core/tests/` and `src/modules/`, and Basic's
numerics on the photo fixture in the Basic and histogram chapter. The placement of Presence, the
mixer, the vignette and grain is `editor-acceptance`'s Presence, mixer, vignette and grain chapter
(`xtask/src/presence_mixer_vignette_acceptance.rs`, under `presence_mixer_vignette` in
`result.json`), driven the same way: Presence after the colour run and before the geometry tail in
every touch order, the mixer after Basic in both touch orders with the same bytes, the vignette
last and recentred on the stage each crop update produces, and grain after the vignette in both
touch orders with the same bytes, within one code of the independent reference's full-resolution
grain at the output pixel on the stage each crop update produces. The Tone curve's own behaviour is
`editor-acceptance`'s Tone curve chapter (`xtask/src/curve_acceptance.rs`, under `tone_curve` in
`result.json`, with its time as `tone_curve_chapter` under `timings_ms`), driven the same way: the
curve after Basic and before the mixer in every touch order with an identical rendered raster;
masked curve layers on two masks after the global one in mask-list order and before the mixer, and
re-sorted with the masks by `mask.reorder {mask, index}`; `query.sample-curve` for the displayed
entry's stored points equal to `luxforge_reference::curve::curve` at all 257 samples to `1e-12`;
and a generated 8-bit grey ramp of every code (whole flat JPEG blocks, so each decodes to exactly
its code) through an S-curve layer within one code of the quantized reference at every code, with
the number of off-by-one codes recorded. The frozen fixture through render on both paths is the
core's `modules` test (`curve`).

### The built-in descriptor snapshot

What the built-in registry publishes is written down once, in
`fixtures/modules/builtin-descriptors.json`: `module.list` with its `host` array, and every method
`schema.list` generates from the modules' and the host's descriptors, with its parameters, source
kinds and superseded fields. `crates/luxforge-core/tests/modules/descriptors.rs` serves
`ModuleRegistry::builtin()`, an ordinary run's registry with no test module, through an owner,
lists both as a JSON client and compares the result with the file byte for byte, so which modules, effects, actions, queries, controls and variants the
build declares is this file's and no other test keeps a list of them; a change meant to keep the
descriptors identical proves it by passing. After an intended descriptor change, regenerate it and
review the diff:

```sh
cargo test -p luxforge-core --test modules -- --ignored generate_builtin_descriptor_snapshot
```

`luxforge-mcp` lists tools without a session from its own copy of `schema.list`,
`crates/luxforge-cli/src/mcp/builtin-schema.json`, which `the_built_in_schema_matches_the_registry`
holds to the registry, so an intended registry change also means regenerating it with
`cargo test -p luxforge-cli --lib -- --ignored generate_builtin_schema_snapshot` and reviewing the
diff.

Beside it, `schema_list_names_developer_only_methods_only_in_developer_mode` serves
`ModuleRegistry::developer()` too and checks that it lists every ordinary method unchanged and adds
exactly the methods the test modules generate, none of which the snapshot holds. The one ordinary
method a developer run changes is `task.fill-generative`, whose `model` choice gains the developer
fake generator first.

What only a developer run serves is written down in `fixtures/modules/developer-descriptors.json`:
the developer-only modules of `module.list` and the methods they generate, compared byte for byte
by `the_developer_descriptors_match_the_committed_snapshot`. `cargo xtask preview-corpus` checks a
corpus recipe's calls against both snapshots: a method only the developer snapshot declares needs
the recipe's `"developer": true`, which opens its catalog with the developer registry, and a
developer recipe must call one. Regenerate it as the built-in snapshot is:

```sh
cargo test -p luxforge-core --test modules -- --ignored generate_developer_descriptor_snapshot
```

### The masking acceptance chapter

`editor-acceptance` also ends with a masking chapter, in `xtask/src/mask_acceptance.rs`, driven the
same way: every step is one JSON request through `OwnerHandle::call`, against its own catalog inside
the run's output directory, with no desktop, no window and no pointer. It proves one thing no
`cargo test` proves at that layer: a catalog written by one owner and read by a fresh one returns
what the first wrote. The five `mask-*` smoke scenarios are where a gesture's own frames and
correlated state live; the mask commands, their refusals, an agent committing under an open mask
gesture, history across mask entries, a maskable module served unavailable and a missing or changed
original are the core's own tests (`tests/mask/commands.rs`, `mask/commands/plan_tests.rs`,
`editor/masks.rs`, `tests/modules/conformance/` and `editor/history.rs`), and the mask kinds'
pixels are the kind-conformance suite's.

The first owner builds the catalog: all five component kinds created from JSON (a gradient, a
radial, the two range selections and a brush through `mask.add-stroke`), one mask composing three
kinds in the three modes, a second stroke on a brush, an amount, an inversion, a geometry patch, a
rename, a masked Basic layer, a masked Presence layer, a masked mixer layer and a masked Tone curve
layer beside the mixer on the radial mask, and two duplicates that copy the bound layers. On the way
it proves the masked curve's placement: `mask.list` lists it once, before the mixer; it changes the
pixels the inverted radial covers and not the core it excludes; the radial mask's duplicate holds
the same layers in the same order, its curve layer placed after its source's; and `mask.reorder`
moving the copy first re-sorts the masked curve layers in `asset.state` into the new mask order.
`render.sample` equals the rendered byte at every probe after the curve and after the reorder. It
then stops. A fresh owner over the same file returns the same revision
and current entry, the masks, components, payloads and bound layers by identity, and the same
`render.sample` values at six positions across the frame. Everything lands in `result.json` under
`masks`, the masked curve's figures under `masks.masked_curve`, and any mismatch fails the command.

One contract shapes how it reads pixels: it reads them with `render.sample` and never renders a recipe
fetched over JSON. A brush component's payload holds its strokes by content address and the resolved
strokes are never serialized, so such a recipe has addresses and no points and rendering it outside
the catalog that holds the store is refused by name. That is the retention contract working. The
oracle `render.sample` is compared with is therefore the owner's own bound stack for the current
entry — its preview evaluation, with every stroke's points bound in from the store — rendered in
process on the fixture's decoded source with the owner's registry.

### Authentic RAW evidence

The `raw-editor` smoke scenario (`cargo xtask smoke --scenario raw-editor --source RAW --manifest FILE --output NEW_DIR`) runs the actual background editor over one RAW file, then reopens the first launch's catalog in a second process. The edit launch passes exposure, gain and custom temperature/tint edits, a sensor-neutral pick at the manifest's point, geometry, undo, Original/current history selection twice (the second pair is the hold-`\` compare once both developments exist) and 100%/Fit. Every frame of both launches passes the plan's universal checks; the scenario's own check the imported source against its manifest entry, a ready render of the displayed entry on every frame with Basic's Exposure, Temperature and Tint showing the recipe they mirror, the displayed entry and layers against history, that each edit moves the photograph's central window and that the historical Original and the reopen show the same picture as the frames they repeat, and the source hash. These comparisons prove reevaluation and state correlation, not controlled color accuracy. Each launch has a 70-second process deadline, since large RAWs and required DNG corrections redevelop the mosaic on several steps. `raw-editor-checks.json` records the comparisons and, as one functional run's observations rather than a distribution, each step's request-to-display time; RAW memory under a heavy edit is the `performance` scenario's over a RAW `--source`. `verify --tier full --manifest FILE` runs the scenario once per manifest source; repeated trials are repeated runs.

A RAW manifest has `format:1` and a `sources` array, and every tool reads one through the one reader, `raw::manifest`, which refuses unknown fields, a file over 1 MiB, an empty or over-long list, a duplicate id or one that is not ASCII letters, digits and hyphens, and a SHA-256 that is not lowercase hex. The editor manifest `verify` and `raw-editor` take gives each source `id`, `path` (relative to the manifest unless absolute), `sha256`, the editor's `mode`, `make`, `model`, upright `source_dimensions:[width,height]`, `orientation` and a fixture-verified `neutral_point:[x,y]`; a mode the [camera catalog](../../crates/luxforge-raw/data/cameras.json) does not declare is refused as the manifest is read. A source whose camera profile declares DNG corrections additionally supplies exact `sensor_dimensions`, `active_area` and `default_crop`, consistent with each other and with the upright size; the scenario checks the import recorded them and a correction provenance for each applied opcode, while the opcode order, calibration and interpretation the profile requires are the RAW adapter's own checks on import. `raw-editor` finds a source's entry by its SHA-256 and keeps a copy of the manifest as `manifest.json`, which `smoke --verify-only` reads again. Keep private paths and derived evidence ignored. Use an explicit absolute `--binary` and the same `CARGO_TARGET_DIR` for build and harness when working across worktrees.

Native and JSON authentic-file tests are opt-in, ignored in the normal test suite:

```sh
LUXFORGE_RAW_OWNER_DIR=/path/to/private/raw LUXFORGE_RAW_PUBLIC_DIR=/path/to/cc0/raw LUXFORGE_RAW_POPULAR_DIR=/path/to/popular/raw cargo test --release --locked -p luxforge-raw --test real_files -- --ignored --nocapture
LUXFORGE_RAW_OWNER_DIR=/path/to/private/raw cargo test --release --locked -p luxforge-cli --test json_cli -- --ignored --nocapture raw::
```

The absence of private fixtures is a skip, not passing authentic-file evidence. Synthetic/reference tests remain normal CI checks.

### Evidence scripts

`{"pinch":{"delta":0.1823215567939546,"x":0.37,"y":0.42}}` supplies a synthetic native magnification increment through the trackpad handler. `delta` is finite and logarithmic (`ln(1.2)` zooms in by 20%); `x` and `y` are canvas fractions in 0–1. It waits for the resulting view's pixels. The `zoom` scenario checks off-centre pinch in and out on both generated photo sizes, source-point anchoring, unchanged history and source hashes, and on macOS installation of the native event monitor. This proves the input handler and rendered result, not physical trackpad delivery or feel.

`{"window_size":{"width":1280,"height":800}}` resizes the window, each side 480 to 4096 points, and waits for the canvas at its new size before the frame. `{"minimap":"ready"}` sends nothing: it waits for the minimap card to show the current stage's own overview, which the desktop logs once per overview as `overview_ready`. `{"modules": …}` is one gesture on the module layout through the desktop's own message: `{"band_menu": ID}`, `"strip_menu"`, `"close_menu"`, `{"move": {"module", "to"}}` (a band menu's move, `to` one of `up`, `down`, `top`, `bottom`), `{"enabled": {"module", "on"}}`, `{"customize": {"toolset", "module"?}}`, `{"tab_move": {"toolset", "module", "to"}}` (a Settings › Modules row selected and its ⌥ arrow pressed) and `"reset_all"`. A gesture that should write and sends nothing fails the step. The frame is captured once every layout write and read in flight has answered and the owner's `module.layout.read` and `module.list` have been read into the step's record as `owner`; the frame's state records the layout the workspace draws by under `module_layout`.

`--evidence-script FILE` takes a JSON array of steps. They run in order after the last `--open`
outcome, each ends in exactly one captured frame numbered after the open frames, and each frame gets
its own `state-<n>.json` and a record in `result.json`'s `script`. A capture reads back the frame
the window renderer drew last rather than drawing a fresh one, so it is taken only once that frame
was built after every update the editor has handled, and the frame's state is recorded at that same
moment: a preview result that arrives beside the capture tick waits for the next frame instead of
leaving the state describing a picture the capture does not show. A step whose frame is due when a
view change asks for a new frame — a zoom that needs a picture at new bounds, a panel toggle — waits
for that frame, so a capture never shows a picture made for the previous bounds. Every step goes through the
messages and owner calls the controls use, so a script exercises the real paths rather than a
parallel implementation. Parsing happens before the window opens; at most 64 steps.

A script can request the busy state of a background analysis action or a merge in progress.
For that step the evidence session defers delivery of one matching analysis answer or successful
merge completion until it has saved the frame. The worker runs normally, progress messages
continue, and a later reply takes the ordinary path. This keeps a quick completion from
removing the control before the screenshot. Ordinary interactions and timing scenarios do
not request this hold.

When the Performance section is sampling, the evidence driver can use its existing ticks
to start a scripted background reference export early in a sampling interval. This gives
the job time to cross the half-second threshold before the next regular read. The sampler
runs at its usual rate and the job must still be running when the section lists it. If it
finishes first, the step fails.

Two launch flags serve usage statistics evidence, in evidence mode only (they require `--evidence-dir`). `--usage-test-receiver URL` gives the launch explicit usage statistics test eligibility with a loopback receiver (http on localhost, 127.0.0.0/8 or `[::1]` with a port): it shows the notice and Settings › Privacy, sends nothing until someone opts in within that run's own isolated preferences, reports the fixed test release `0.0.0+000000e71de5` and runs its statistics worker on a clock the `usage advance` step moves. `--evidence-config DIR` keeps an earlier evidence run's existing `host/config` directory as this run's configuration, so what one launch stored, such as its usage statistics choice, is what the next one reads.

`--evidence-data DIR`, also evidence mode only, does the same for an earlier run's `host/data`, which holds the [external module](../design/module-manager.md#lifecycle) store (`modules/modules.json` and `modules/packages/`) and its caches, the compiled code (`modules/compiled`) and the GPU program probes (`modules/probes`): the modules one launch installs are what the next loads. Both directories must be an evidence run's (`…/host/data`, `…/host/config`). With `--evidence-catalog`, the `external-module` journey's four launches share one data root, configuration and catalog. The `modules` script step drives Settings › Modules and records the owner's `module.layout.read`, `module.list` and `module.package.list` beside its frame: `{"install": PATH}`, `"review_install"`, `{"uninstall": M}`, `"confirm_uninstall"`, `"dismiss"` and `"relaunch"`, which records the command it would start and quits nothing, drive the external rows ([external modules on the desktop](../design/module-manager.md#external-modules-on-the-desktop)), and `{"probed": M}` waits until M's GPU program is neither pending nor being checked. Its strip menu, move, customize and install gestures fail the step while `modules.manager` is off.

Two more serve the [unsupported-catalog sheet](../design/auto-update.md#launching-past-an-unsupported-catalog), also in evidence mode only. `--evidence-catalog CATALOG` opens CATALOG as the run's remembered catalog in place of one inside its evidence directory, and cannot be combined with `--catalog`. When this version refuses it as another version's, the run captures the sheet as `unsupported-catalog.png`, with its state in `unsupported-catalog.json`. It then takes the choice `--evidence-unsupported-catalog start|quit` names, and fails without one. After Start a new catalog, the run continues as an ordinary evidence run over the new catalog.

`--evidence-move-to-applications`, also evidence mode only (it requires `--evidence-dir`), shows the [move into Applications](../design/auto-update.md#moving-into-applications) question once the workspace is usable, wherever the run's app is, so it can be captured; its buttons move nothing and log `move_to_applications_skipped`. The `move-to-applications` smoke scenario passes it.

`--evidence-select-introduction`, also evidence mode only (it requires `--evidence-dir`), shows the [Select introduction](../design/select-introduction.md) the first time Select is shown after the opened frame is captured, while the run's own preferences do not record it as seen. The `select-introduction` smoke scenario passes it.

`--update-fixture FILE`, also evidence mode only (it requires `--evidence-dir`), replaces the launch's update port with a scripted one, so the update offer, its variants and Settings › General's Updates group can be captured without a feed, a download or a platform updater. The file is one JSON object, every field optional, unknown fields refused: `mechanism` (`sparkle`, the default, `linux-payload`, `linux-notify` or `unavailable` with a `reason` such as `outside-applications`), `build`, `release` (`version`, `build`, `notes_url`, `catalog_format`, which defaults to this build's so another value is a catalog format change, and `prerelease`), `progress` (`received`, `total`) and `ready` once a check has found the release, `launch_check` (default true: one check as the launch first applies its policy with checks on) and `refuse_install` (`code` `conflict` or `not-ready`, `message`, `data`) for the next `update.install`. A check ends as soon as it starts. An install the port accepts is recorded and does nothing else, and Release notes and Download record the page without opening a browser. The `update` script step drives it. For example: `cargo xtask develop --background --hidden-window --evidence-dir NEW --update-fixture FIXTURE --evidence-script SCRIPT`.

The steps are one set of serde types, the `luxforge-evidence` crate: the desktop parses a script
with them and xtask builds every scenario's script from them, so a step has one spelling on both
ends. Parsing is strict. An unknown step kind or field, a missing field, or a value of the wrong type
or out of its range fails the whole script with an error that names the step's position and kind,
such as ``evidence script step 2 (slider): missing field `action` ``, and a refusal never quotes a
secret. A script xtask writes is in its canonical form, which is also the form the editor records
each step in: defaults a hand-written script may leave out, such as a slider's `release` and
`cancel`, are spelled out, and a step carrying a secret is kept and recorded with it redacted.

```json
[
  {"api": {"method": "edit.crop-fit", "params": {"aspect": "16:9", "angle": 0}}},
  {"draft": {"start": true}},
  {"draft": {"rect": [40, 24, 300, 200]}},
  {"draft": {"preset": "1:1"}},
  {"view": {"zoom": 100}},
  {"draft": {"apply": true}}
]
```

Each step is an object with exactly one key.

- `api` sends one owner request. For a method that is not an edit of the open asset, such as
  `preset.list`, `session.state` or `preset.delete`, the request is sent as written, with the open
  asset's `asset_id` only when the method names one and a fresh `{request_id, actor}` envelope when
  `schema.list` says it carries one, and its frame is captured when it answers; the answer is
  recorded as the step's `result`, and after a `preset.*` method the library is listed again before
  the frame is captured. For an edit of the open asset — a method whose schema names the
  `revision` envelope and an `asset_id` — the desktop fills `asset_id` and the `mutation` envelope
  itself — the current state's revision and a fresh request id — and rejects a script that sets
  either, so any asset mutation works, `history.undo` included. Its frame is captured when the resulting preview
  reaches the GPU: the same `render_ready` correlation an `--open` uses. A module settings write
  (`module.settings.*`, `module.profile.*`, whose schema names the `revision` envelope and no asset)
  carries the settings revision the desktop holds for its `module_id`, and a `profile_id` may name a
  profile by `{"name": label}` or by its position in the module's settings read, resolved to the
  identity the host assigned. After any `module.*` or `task.*` method that names a module, the
  desktop reads that module's settings and status again, as it does after another client's change,
  and the frame is captured once that read has answered and any job it found reports progress. A
  `module.settings.set-secret` step's `value` is kept and recorded as `<redacted>`.
- `agent` sends one edit of the open photograph through a second client, an agent editing beside
  the person: `{"agent": {"method": "edit.transform", "params": {"transform": "rotate-right"}}}`.
  The client is registered on the desktop's own owner at the run's first `agent` step and
  disconnected when the run ends. The desktop fills `asset_id` and the `mutation` envelope as an
  `api` edit's, with the revision it holds, a fresh request id and the actor `evidence-agent`, resolves name
  references the same way, and rejects a script that sets either. The desktop sends nothing itself: the owner wakes its event sync
  for the other client's change, the sync reads it back as a change made elsewhere, and the frame
  is captured once the agent has its answer and the frame of the entry that request committed has
  been presented (`waited_for` `agent`), so an open draft is conflicted exactly as another client's
  commit conflicts it. An answer that commits nothing is captured on the next frame, and a refused
  one is recorded as failed. The event sync runs in every evidence run as it does in a session; it
  reads only what the owner wakes it for, which is another client's change or a job of the
  desktop's own that ended (an import, an export, a module task). An `agent` step may also send a
  host method, such as `{"agent": {"method": "preferences.set", "params": {"theme":
  "luxforge.dark"}}}`: as written, with `asset_id` when the method names one and a request
  envelope with the agent's actor when its schema names one (a module settings write is refused).
  It is captured once the agent has its answer, the event sync has read past the event that answer
  was given at, and nothing the sync started reading — the preferences, the theme library, the
  flags, a theme to draw — is still in flight (`waited_for` `agent_host`).
- In an `api` or `agent` step's `params`, a `job_id` may be written `{"started_by": "task.NAME"}`
  instead of an identity: the job the run's latest earlier call of that task started, once it has
  ended ready. `gpu-qualification` resolves it, sending a task with a request envelope and waiting
  for its job. The desktop's evidence driver resolves a fill task's reference (`task.fill-…`) to
  the newest job the desktop's Remove started on the open photograph, and refuses any other, so a
  desktop script writes any other job's identity.
- `draft` drives the crop draft: `start`, `reapply`, `angle` (typed into the angle's box and
  submitted), `nudge` (`-1` or `1`: one press of the angle's − or + button), `angle_rail` (a drag
  through rail fractions, then its release), `preset` (a declared aspect option, by name), `rect` (`[x, y, width, height]` in box pixels, applied as two corner gestures,
  top-left then bottom-right), `swap`, `lock`, `option`, `guide`, `apply`, `cancel`. `start` and
  `reapply` open or rebase the frame at once and wait for the crop layer's truncated input-stage
  preview under it (and a reapply for its `draft.reapply` too), `apply` waits for its committed
  pixels, and the rest are captured on the next rendered frame.
- `slider` drives one gesture on a generated control: `{"action": "set-basic", "parameter":
  "exposure", "values": [0.25, 0.5, 0.75]}` sends one pointer move per value as the slider widget
  publishes it: the rail fraction that sends that value through the parameter's declared rail
  (its soft range and fine step), the same `Fraction` message a drag produces. A value no fraction
  sends, outside the rail or off its fine grid, fails the step with each such value named. Each
  move sends its `draft.set` and the one preview job for it as soon as nothing is in flight; there
  is no tick to wait for. `"release": true` ends it with the widget's release, which commits once;
  `"cancel": true` ends it with Escape; neither
  leaves the gesture open and captures the frame once the draft has drained, so the pixels belong to
  the newest value it sent. A second `slider` step naming the same control continues the same
  gesture. An `"interval_ms": 8` field paces the values instead of sending them all at once: one
  value is sent per tick of a timer gated on the step still having values left to send, so a wild
  drag can be scripted without the harness deciding what reaches the owner. Each paced value is
  recorded as its own `slider_step_value` event (`{"value", "index"}`), even one the core's own
  gesture round trip coalesces away, so the harness can time an input that never reached the owner.
  Without `interval_ms` every value is sent at once.
- `double_click` double-clicks one drafting slider's rail: `{"action": "set-raw",
  "parameter": "temperature", "value": 5000, "gap_ms": 120}`. The first press is the rail's move to
  `value`'s fraction, which opens the gesture, and its release, which commits it; `gap_ms` (0 to 250) after that
  release, one timer tick sends the reset the rail's wrapper publishes for the second press,
  whatever the commit is doing by then. The frame is captured once nothing the two presses started
  is in flight. `double_click_first`, `double_click_second` and the reset's own
  `field_reset_queued`, `field_reset_sent` or `field_reset_dropped` events record the order, and a
  refused request logs `command_failed`.
- `slider_draft` answers an open gesture's Changed elsewhere notice: `"discard"` or `"reapply"`.
- `field` types into one generated field: `{"action": "set-basic", "parameter": "exposure", "text":
  "1.5"}`, with `"submit": true` for Enter, which commits that one field without a draft.
- `curve` drives one curve editor gesture, named by `event` beside the control's `action` and
  `parameter`: `move` drags point `index` through `points` (one pointer move each) and drafts, with
  `finish` `open`, `release` or `cancel`; `add` (`point`) and `remove` (`index`) commit at once, as
  the editor's own add and remove do; `channel` (`index`) selects a channel; `points` (`open`)
  opens or closes the Points list, which sends nothing and captures the next frame; `type`
  (`index`, `axis` 0 for the input or 1 for the output, `text`) types into that point's field and
  presses Enter, which commits that one coordinate. A `type` into a closed list, a refused add or
  remove, and a typed value the kind refuses fail the step with the status bar's text.
- `reset` runs a declared reset: `{"module": "luxforge.basic"}` is the module's own header reset and
  `{"module": "luxforge.basic", "group": "Tone"}` is that control group's, found by its label.
- `pick` clicks the photograph at a pixel of the raster on screen: `{"x": 120, "y": 80}`. What the
  click does is the active canvas mode's own declared pick, so a `workspace` step selects the mode
  first; a mode that declares none fails the step. A pick that commits is captured on the render it
  produces, and one that is refused on the status it leaves.
- `view` sets the zoom through `view.set`: `{"zoom": "fit"}` or a percentage from 10 to 1600, as a
  number.
- `pan` scrolls the percent-zoom canvas to a fraction of its scrollable range on each axis:
  `{"x": 0.5, "y": 0.5}` is the centre and `{"x": 1, "y": 1}` the far corner. It goes through the
  same scrollable a Space drag scrolls, and is captured once the offset the scrollable reports has
  reached the session through `view.set`, so `state.surface.view` carries the pan the frame was drawn
  at. At Fit there is no scrollable and the step fails.
- `key` (`{"key": "w"}`, one letter or digit, `"Escape"`, or a chord written as an action's
  `shortcut` is, such as `"Command+U"`) presses one key with no text field focused, through the
  desktop's own key table: a key that enters a canvas mode is captured once the session follows, a
  module action's chord once its request settles, a Select key (`g` among them) once Select has
  nothing in flight, any other bound key on the next frame, and a key the table does not bind
  fails.
- `select` is one gesture on the Select workspace, sent through the message its control or the key
  table sends: `{"switch": "select"}` or `"develop"` presses the title bar's workspace switch;
  `{"source": "Konstanz · 12–13 Sep"}` presses the source row showing that name, or that name and its
  dates; `{"arrow": {"direction": "right", "extend": true}}` presses an arrow key through the key
  table, Shift held when `extend`; `{"choose": {"menu": "group", "item": "Day"}}` opens the Camera,
  Kind or Group chip's menu or the sort's (`camera`, `kind`, `group`, `sort`) and chooses the item
  with that label, or presses a pick segment (`pick`); `{"click": {"position": 5, "shift": true}}`
  presses the grid cell showing that view position, with Shift or Command (`command`); in the loupe
  an `arrow` steps its frames (`left`, `right`) and moments (`up`, `down`), and a `key` step's `e`,
  a digit, `z`, `c`, `p` and `Escape` are the loupe's, each captured once the frames on screen are
  decoded at their size and the focus check's region has landed; and
  `{"agent_pick": {"positions": [5]}}` has the run's second client (as for `agent`, actor
  `evidence-agent`) pick the files at those positions with `pick.set` (`"picked": false` clears
  them); `{"folder": "/path"}` browses that folder as Browse a folder… does, bypassing only the
  native dialog; `{"library": "undo"}` presses `Cmd+Z` through the key table (`"redo"`:
  `Shift+Cmd+Z`); `{"pick_all": {"position": 12}}` scrolls the grid to the bracket holding that
  view position and presses its header's Pick all; `{"merge": {"position": 0}}`
  scrolls to the bracket holding that view position and presses its header's Merge HDR, captured
  once the merge's pending row shows the job's first progress, and `"merged"` is captured once that merge has ended ready and the view read again
  holds its result, selected, with nothing Select asked for in flight; a merge that is refused,
  fails or ends before its progress shows fails the step, and either step records the job's last
  record and the requests the desktop sent as `merge_record` and `merge_sent`; and
  `{"add_folder": "/path"}` adds that folder
  as Add a folder… does, bypassing only the native dialog, scrolls the sources panel to On disk,
  and is captured once its listing has ended and the indexed folders have been read again, with
  the owner's own `index.folders` recorded as `owner_indexed`; and `"introduction"` presses the
  title bar's **?**, captured on the next frame, and fails when Select is not shown or the
  [Select introduction](../design/select-introduction.md) is already open. `P` is a `key` step. Each is captured once
  nothing Select asked the owner for is in flight — the events, the cards and volumes, the catalog's
  counts, the view, its facets, a staleness check, a change's label, a folder listing and the rows
  near the screen — so a pick, Pick all, undo or redo is captured with its view evaluated again,
  and an `agent_pick` only once
  the desktop has evaluated its view again, which it learns of through its own event sync; switching
  to Develop is captured on the next frame, and a folder once the index lane has read it and it is
  viewed. A settled step records `owner_browse`, the owner's
  `session.state` `browse` block for the desktop's client, so a frame's selection can be checked
  against what the owner holds, and `owner_merge_jobs`, the HDR merges `activity.list` lists running or recent. A frame's `select.stacks` lists the
  stacked rows the desktop holds as their cells draw them, and its Info panel's stack band is
  `select.info.stack`. A source row that opens the native folder dialog, a menu item that
  does not exist and a position whose row is not read fail the step.
- `loupe` is one gesture on the open loupe that its timing needs: `{"arrows": {"direction":
  "right", "count": 30, "interval_ms": 30}}` waits until the look-ahead is warm — every frame the
  loupe wants, on screen and ahead, decoded at its size or with nothing more to wait for — records
  `loupe_warm`, then presses the arrow `count` times (1 to 240) through the key table,
  `interval_ms` apart (1 to 1000; a single press takes none), the first a press and the rest the
  key's repeats, and is captured once Select has nothing in flight after the last;
  `{"pointer": [0.3, 0.3]}` moves the pointer over the picture to those fractions of it, recorded
  as `loupe_pointer_sent`, and is captured once Select has settled, with the focus check on once
  the region under the pointer has landed. A closed loupe fails the step. Wherever events are
  written the loupe records what a timing harness pairs: each key that moves the active frame
  (`loupe_key`, with `pressed_ms` from the start of its handling, where it moved from and to and
  whether that frame was already `ready`), `Z` (`loupe_focus`), each region asked for
  (`loupe_region_asked`), and, from the model just derived, each picture the active frame presents
  (`loupe_presented`, under its own item and preview key, a stand-in said so) and each region the
  inset presents (`loupe_region_presented`). Presented means the update whose redraw draws it, as
  for `preview_displayed`, not scanout. Each frame's `select.loupe.frames` block also records the
  most decoded bytes the loupe has held at once (`peak_bytes`), kept when its frames are released.
- `grid_scroll` (`{"px_per_frame": 60, "frames": 240}`, 1 to 2000 logical pixels on each of 1 to
  1000 frames) scrolls the Select grid down on each frame of the window's own frame clock, which it
  subscribes to only while it scrolls, sending the offset the grid's scrollable publishes, as a
  steady trackpad scroll does. Each frame is recorded as `grid_scroll_frame` (the frame's time, the
  offset, the cells on screen drawing a decoded preview, the placeholder while one loads, or
  nothing ever, and the grid's decoded preview bytes against its budget), and the grid records
  `select_scrolled` in the update that adopts an offset, the one whose redraw draws it. It is captured once Select has nothing in flight after its last frame,
  or after the frame that reached the end of the grid; a grid that is not shown fails the step.
- `missing` is one gesture on Select's Missing originals, sent through the message its control
  sends: `{"find": {"group": "2026-09 Konstanz", "folder": "/path"}}` presses Find in a folder… on
  the group developed from the folder of that name and answers the folder dialog with `folder`,
  captured once the search has ended; with `"stop": true` Stop search is pressed as soon as the
  search is running (the step records `stopped_job`, and fails if the search ended first), captured
  once its job has ended; `{"filter": "needs_you"}` presses a filter segment (`all`, `found`,
  `needs_you`, `not_found`); `{"row": "DSC_0101.JPG"}` selects the row of the photograph whose
  original has that name; `{"choose": {"file": "DSC_0107.JPG", "index": 1}}` opens that row's
  Choose… menu and chooses its file at `index`; `"relink"` presses Relink N (the step records
  `relink_pairs`); and `{"locate": {"file": "DSC_0108.JPG", "path": "/path"}}` presses that row's
  Locate… and answers the file dialog with `path`. Each is captured once nothing Missing originals
  asked the owner for is in flight — the list, a search, a Locate, a relink and the selected row's
  facts. A step fails when Missing originals is not shown, or the group, row, action or menu file
  it names is not there or is refused. Each frame's `missing` block records the groups as
  `source.missing` answered them, each search's rows as `source.find` answered them with paths
  under the searched folder, what the view draws, the pairs Relink would send and the Info panel.
- `catalog` is one gesture on the catalog in Select, sent through the message its control sends, as
  the view model offers it: `{"source": "Real photographs"}` presses the catalog folder or
  collection row of that name, and a folder named by its path from the top level (`"2026 ›
  Konstanz › 12 Sep"`) once each closed folder on the way is opened by its disclosure; `{"search": "Luzern"}` types that text into the search field;
  `"metadata"` presses the Metadata chip; `{"facet": {"column": "camera", "value": "iPhone 15
  Pro"}}` presses that value of a Metadata browser column (`date`, `place`, `camera`, `lens`);
  `{"edited": "Not edited"}` chooses from the Edited chip's menu; `{"rename": {"folder": "A",
  "name": "B"}}` chooses Rename… from the folder's menu, types the name and presses Return;
  `{"nest": {"folder": "A", "into": "B"}}` and `{"merge": {"folder": "A", "into": "B"}}` choose
  Move to… or Merge into… and the folder listed as `B` (`Top level` for Move to…); `{"new_folder":
  "A"}` presses the Catalog heading's `+` and New folder, types the name and presses Return;
  `{"move_to": "Bodensee"}` and `{"add_to": "Print order"}` press the Info panel's Move to… or
  Add to… and choose the folder or collection listed so, for the selection; `{"save_smart":
  "Name"}` presses Save as smart collection…, types the name and presses Return; `{"apply_preset":
  "Warm"}` opens the Develop band's Apply preset… and chooses that library preset, captured once
  its batch has ended and what it changed has been read again; `"export"` presses Export N…,
  captured once the Export sheet it opens in batch mode has planned (the sheet's own `export` steps
  then choose the folder and press Export); `"report"` presses
  the status bar's Report; `"remove"` presses the Info panel's Remove from catalog…, `"delete_key"`
  presses ⌫ through the key table and `"empty_removed"` the filter bar's Empty Removed…, each
  captured with its confirmation; `"confirm"` presses the confirmation's button; `"put_back"`
  presses the Info panel's Put back; `"send_back"` presses its Send back, failing with the reason
  when it is refused; `{"context": 5}` right-clicks the grid cell showing that view position,
  opening the selected photographs' menu; and `{"context_choice": "Send back"}` chooses from it. Each is captured once nothing Select asked the owner for is
  in flight and no batch or emptying of the desktop's runs (a gesture that asked for nothing, such
  as the Metadata browser opened over counts it holds, on the next frame), so a library change is
  captured with its view and lists read again. A row, column value, menu choice or refused choice
  that is not there fails the step, naming what is. Each frame's `select.catalog` block records the
  folders and collections listed, the filter bar, the whole query shown, the owner's facets and
  the Metadata browser's rows, the source's total, the Info panel's organize and Develop bands, the
  last batch's request, its `job.read` record and the report shown, the sheet over the centre, and
  each `catalog.empty-removed` call with its answer.
- `wait` (`{"ms": N}`, 1 to 10000) asks nothing of the editor for at least that long and then
  captures. The evidence run's own 250 ms tick keeps rebuilding the view meanwhile, so the frame
  shows what repeated rebuilds with nothing new to show did.
- `gpu_warmed` (`{"quiet_ms": N, "ms": M}`, N at most 10000 and M from N to 60000) asks nothing of
  the editor for at least `quiet_ms`, then until the GPU preview's compile thread has compiled
  everything handed to it — the desktop's newest warm list taken (`gpu_preview_warmed` equal to
  `gpu_preview_warm`) and `gpu_preview_compile_pending` zero — or until `ms` from the step's
  start, and captures. Its record's `gpu_warmed` says whether it `finished`, how long it waited
  and what was still pending.
- `workspace` sets any of `state_panel`, `tools_panel`, `mode`, `thirds`, `clip_shadows` and
  `clip_highlights` through `workspace.set`, naming only the fields that actually differ from the
  session's own; captured on that round trip, or immediately when nothing differs. A step that
  switches a clipping overlay **on** waits instead for that overlay's own bounded texture to reach
  the GPU, so its frame shows the mask rather than the photograph a moment before it.
- `preview` selects a loaded history entry by its sequence number (`{"sequence": N}`) or returns to
  the current state (`"current"`), exactly as a history row's click or "Return to current" does.
  Captured once its pixels reach the GPU.
- `palette` opens the command palette and types a query: `{"query": "text"}` captures the next frame
  with the palette open; `{"run": "text"}` additionally runs the first matching entry, settled the
  way that entry's own message would be.
- `canvas_hover` (`{"x": 0.5, "y": 0.5}`) routes a native cursor move through the laid-out widgets,
  using fractions of the visible photograph. `canvas_hover_sweep` takes `points` and `interval_ms`:
  at most 240 positions, 1–1000 ms apart, and at most 10 seconds total. Overdue positions coalesce
  before dispatch; the result records emitted/coalesced inputs, cursor geometry and matched editor
  timings. Each step captures its final native frame. These measure CPU geometry submission and
  renderer readback, without a GPU-completion or display-scanout claim.
- `preset` clicks one row of the Presets section: `{"name": "Soft film", "group": "Synthetic"}`.
  The name matches exactly, case included, and `group` is needed only when two groups hold that
  name; no match, or more than one, fails the step. The click is the section action's own
  `ActionMessage::Run`, so the frame is captured on its pixels like an `api` step's.
- `preset_hover` takes the same name/group pick as `preset`, or `null` to leave. It captures the temporary draft picture or restored committed picture without a commit. `preset_amount` moves the real Amount control with `{"value": 50, "release": true}`; without release it captures the draft, and release commits once for a selected preset.
- `preset_create` fills the create form through its own messages and presses Create:
  `{"name": "Tone only", "group": "User presets", "groups": ["Basic · Tone"]}`, where `groups`
  lists exactly the checkbox labels to leave checked and `group` defaults to the form's. With
  `"submit": false` the form is left open and filled, and the next frame shows it. A submitted
  form is captured once the library answers.
- `preset_delete` opens a row's menu and chooses Delete: `{"name": "Tone only"}`, matched as
  `preset` matches. Captured once the library answers.
- `preset_import` imports one file through the section's own import task, bypassing only the native
  dialog: `{"path": "fixtures/presets/develop.xmp"}`, relative to the editor's working directory.
  Captured once the library answers; a refused file is a failed step.
- `performance_cancel {row}` presses Cancel on a displayed running Performance job row, numbered from zero, and captures its command answer; a row without an enabled Cancel fails the step. The `capabilities` scenario cancels a real held task through this button and verifies that its accepted edit remains intact.
- `performance` opens or closes the state panel's Performance section through its heading's own
  message: `{"expanded": true}` or `{"expanded": false}`. Opening it, with the state panel shown, is
  captured once the section's first `resources.read` and `activity.list` have answered, so the frame
  shows figures rather than dashes; closing it, opening it under a hidden panel and asking for the
  state it is already in are captured on the next frame. The section is open at every launch, so
  every scripted run samples once a second unless its script closes the section.
- `settings` opens the Settings sheet at a tab, as its title bar button and tab rail do, or closes
  it: `{"open": true, "tab": "appearance"}`, where `tab` is `general`, `appearance`,
  `models` (where the sheet lists it), `agents`, `experiments` or, in a launch with usage statistics test eligibility, `privacy`, and Experiments when left out, or `{"open": false}`. Opening is captured once
  `flags.list` has answered; closing, moving an open sheet to another tab and asking for the state
  it is already in, on the next frame.
- `flag` changes one flag through its row's own control while the sheet is open:
  `{"id": "proof.number", "value": 75}`, or `"value": null` for Reset. A toggle takes a boolean and a
  choice one of its options; a number is typed into its field and Enter pressed. A change the row
  sends is captured once `flags.set` has answered; a number the field refuses sends nothing and is
  captured on the next frame with the refusal in the status bar. A flag the sheet does not show, a
  value its control does not offer and a Reset with nothing stored fail the step. `state.json`
  carries a `settings` summary: the tab, the flags as last listed, every row as drawn and the writes
  outstanding.
- `agents` is one gesture on Settings › Agents, with the sheet open at Agents. `{"listed": [labels]}`
  reads `session.clients` again each time the event log records a connection, an identification or
  a disconnection, and captures once the Connected list shows exactly those labels in order
  ("Unnamed client" for a client with none) with nothing in flight; `[]` waits for none, which is
  how a script waits for a client another process connects. `{"client": id}` chooses a client by its
  `luxforge-mcp config` id and `"copy"` presses Copy, each captured on the next frame.
  `{"disconnect": label}` presses Disconnect on the first row with that label and captures once
  `session.disconnect` has answered and the list read after it no longer shows the row. A client
  the tab does not offer, nothing to copy and a label the list does not show fail the step. A
  frame's `settings.agents` records the server as looked for, the chosen client, the configuration
  and rows as drawn, what Copy copied and `session.clients` as the desktop last read it.
- `open` opens one file as Open… does, bypassing only the native dialog: `{"path":
  "fixtures/s0/orientation-1.jpg"}`, relative to the editor's working directory. It is captured once
  the picture is on screen, as each `--open` is.
- `usage` is one usage statistics gesture, refused in a launch without test eligibility
  (`--usage-test-receiver`), except an `await` whose only condition is `edited`, which any launch takes. `"notice"` waits for the startup claim to settle and captures;
  `{"answer": "share"|"decline"}` presses one of the notice's buttons; `{"share": bool}` turns the
  Privacy switch, with the sheet open at Privacy, and waits for `usage.set`; `{"details": bool}`
  opens or closes What is sent. Two forms follow delivery: `{"advance": SECONDS}` (1 to 3600) moves
  the statistics worker's evidence clock forward and wakes it, so a window falls due without real
  waiting, and captures at once; `{"await": {"attempts"?: N, "accepted"?: N, "effective"?: bool,
  "edited"?: true, "timeout_ms"?: MS}}` reads `usage.read` again each evidence tick until every
  condition it names holds (at least `attempts` batches handed to the transport, at least
  `accepted` accepted, collection effective or not, or the open photograph at a newer revision than
  when the step began, as another client's edit brings), then captures, and fails after
  `timeout_ms` (default and at most 30000). It is how a script waits for an outside client or the
  receiver. Every frame's `state.json` carries a `usage` summary: the notice and the Privacy tab as
  drawn, the stored and effective consent, the destination and `usage.read`'s `diagnostics`, never
  an identifier.
- `update` is one automatic-updates gesture, against whatever the launch's update port reports
  (an evidence launch scripts it with `--update-fixture`). `"offer"` captures the update offer once
  it is on screen; `"check"` presses Check now and waits for `update.check`'s answer;
  `{"notice": "release_notes"|"install"|"download"|"later"|"skip"}` presses one of the offer's
  buttons and waits for its answer, and fails if the offer does not show that button or is waiting
  on an install or skip. Every frame's `state.json` carries an `update` summary: the status as last
  read, the calls in flight, the offer as drawn and, with Settings open, the Updates group as drawn.
- `theme` chooses a theme as its Appearance row does, by id or, for an import whose id is new on
  every run, by name: `{"id": "omarchy.nord"}` or `{"name": "Linen"}`. It is captured once the
  theme is drawn, or Luxforge Dark in its place with the reason in the status bar, and the
  preference writer has stored the choice; a theme the library does not list fails the step.
- `theme_import` imports one Luxforge theme document through Import theme file…'s own task,
  bypassing only the dialog: `{"path": "fixtures/themes/paper.lftheme"}`. `theme_import_omarchy`
  imports an Omarchy theme folder, or a folder of them, through Import Omarchy theme…'s task:
  `{"path": "fixtures/themes/omarchy"}`. Both are captured once every `theme.import` and the
  listing after them have answered; the Omarchy step records what each theme became
  (`folder_import`, with each import's report) and fails only when the folder is refused as a
  whole, since a conflict or a theme that fails is the import's own outcome. Every frame's
  `state.json` carries a `theme` summary: the theme drawn and the choice it answers for, its mode,
  why a choice is not drawn, its generation, its surround, background, surface, control and text
  tokens, the library as last listed and the last folder import's outcomes.

- `capability` drives one gesture on a module's task control or the consent notice through the message that control sends: `{"module", <one of>, "wait"?: false}` with `task` (`{task}`), `consent` (`"allow"` or `"deny"`), `apply` or `settle`. A module's settings, profiles, secrets, grants and resources are set with `api` steps. A step is captured once its round trips have answered and the jobs it started have finished; `"wait": false` captures as soon as a started job reports progress, and a later `settle` captures once the module's jobs are done. `state.json` carries a redacted `capabilities` summary per module — the settings as `module.settings.read` answers them (a secret only as `secret_present`), each resource's state, the jobs, each task's newest run, the permission counts, the open consent and the block's status line — and stack layers carry their `artifacts`.

A step that cannot be sent is recorded with `"status": "failed"` and its reason and still captures a
frame, so a refused step is visible in the evidence instead of missing from it.

Each scenario's plan and checks are documented in its own module (`xtask/src/*_smoke.rs`, with the table of rows in `xtask/src/smoke.rs`), and `cargo xtask smoke --list` names every scenario with what it proves, the launches and frames it makes, what it opens and its window. Most write the values they measured and their tolerances to a `*-checks.json` file in the run's output. A scenario's script is the steps above, so what a step does is specified here and what a scenario asks of it is in the scenario. The gallery board and the controls scenario's generated panel are different widths; both need visual review alongside their automated checks.

`editor-latency --control wheel` measures the Shadows grading wheel by default; with
`--action set-mixer --parameter grade-global-hue` (or another declared wheel's hue), it measures
that wheel. Drag and commit modes send hue and saturation together through the shipped wheel
geometry, expand the mixer and select the tabs of the wheel's own large view before timing. Reports
check both fields in each patch and that the wheel is drawn; they retain the patches and positions.

`grade-performance --source JPEG_OR_RAW --output NEW --samples 30` compares HSL alone
(Red hue +20, Blue saturation +15) with the same HSL plus Shadows 210°/30,
Highlights 45°/20 and Global luminance +5, in release on a quiet host behind the timing lock.
Both workloads run on one owner and one prepared original, alternating sample by sample after one
warm-up of each, so host drift falls on both sides alike; each commit sets its workload's full
fields (the HSL-only one returns the grade to its defaults), so every commit changes the photo.
It measures public-owner commits, whole-frame reference renders, verified centre samples and
serial JPEG export completion, with RSS sampled between operations, and writes `result.json`.
The headless owner uses the reference renderer for samples and export; desktop GPU and peak RSS
figures come from `editor-latency`. These are scoped workloads, not Lightroom measurements.

`editor-latency --control curve` drags point 1 of a curve with the curve editor visible, in drag or commit mode only. Without `--action` it is the developer controls proof's middle point, in a developer launch with the proof section expanded and the tools panel scrolled to its end; the proof's colour stage is identity, so this measures the control, query, draft, preview and upload path and no image algorithm. `--control curve --action set-curve --parameter luminance` measures the Tone curve instead: the action must be a registered, non-developer field-patch action and the parameter one of its curve parameters, so a number parameter is refused with `--control curve` and a curve parameter without it, each by name. The ordinary launch commits `[[0, 0], [0.5, 0.5], [1, 1]]` through the action first (naming `Mask 1` with `--mask`), so point 1 is a mid-tone point rather than the white point, collapses every section the panel lists above the module, expands the module's and scrolls the panel to its top, and checks that frame for the seeded, sampled curve before timing; every drafted frame then runs the curve's colour unit. Slider remains the default workload. Every workload reports against the same provisional input-to-presented-frame target (16 ms p95, acceptable below 32 ms) and retains all samples.

`detail-performance` complements the desktop measurements with the public core renderer and catalog
API, including the owner's tile service and export lane. It requires a release xtask build, accepts only the
planned 24 MP and 60 MP JPEG workloads, defaults to 30 samples and takes the host-wide timing lock.
Run each source sequentially on a quiet host after integration code and relevant native functional
checks are finished. Outstanding photographic gates or an unavailable display density stay
unqualified; scoped measurements at the tested density can proceed with that limit recorded. No
timing runs overlap builds, tests or another plan's measurements.

```sh
cargo run --release --locked --package xtask -- detail-performance --source fixtures/generated/24mp.jpg --output NEW_24MP_DIR --samples 30
cargo run --release --locked --package xtask -- detail-performance --source fixtures/generated/60mp.jpg --output NEW_60MP_DIR --samples 30
```

`--case render|export|points|sharing` isolates a workload in a fresh process/output directory;
`all` is the default. The helper commits luminance 25, colour 25 and sharpening 40 plus Basic
exposure +0.5 EV. Full render includes compilation, while export measures request-to-ready,
quality-90 encoding and durable publication with metadata off. Decode/preparation is outside these
timers. The points case reopens and prepares an owner for every sample, then measures its first and
second 25-point neutral query. Warm means the second request on that owner; each query is one call
to the owner's reference tile service, which renders the prefix's frame for it. It also measures the
first colour-limited brush tick through the same service and a later tick using the same draft memo. Sharing checks allocation identity for prepared
jobs and default/ancillary-only Detail; it is a functional check without a latency distribution.

`result.json` retains every observation, nearest-rank distributions from `luxforge-testbase`,
executable/source/lockfile hashes, git identity, recipe, run identity and host load. It writes failed
status explicitly and preserves completed cases. `resources` separates exact colour/spatial budget
counters from OS process memory. OS high-water marks include earlier cases in the process, so use
isolated `--case` runs for attribution. Private cache counters, GPU residency and backend staging
remain unmeasured. This helper launches no editor and
does not measure native presentation, RAW residency or photographic quality. The generic `timing`
tier does not run this Detail matrix automatically.

`detail-grid-performance --source JPEG --output NEW_DIR --samples 30` requires a release build and
the exact planned 24 MP or 60 MP JPEG dimensions. It measures value-mask input grids through a public
`Latest` worker and its per-worker input-grid cache. It calls the production
coverage evaluator for a 2880×1800 dense overlay and a 28×19 sparse thumbnail, pairing a first grid
build with reuse after changing only `mask.amount`. The report keeps generation, evaluation and
source identity, grid keys/hashes/cell counts, publicly reported cache bytes and resource budgets.
These are headless coverage timings; private hit counters, GPU presentation and backend staging
remain unmeasured. It is a separate command with the same quiet-host timing lock and is not run by
the generic timing tier.

```sh
cargo run --release --locked --package xtask -- detail-grid-performance --source fixtures/generated/24mp.jpg --output NEW_GRID_DIR --samples 30
```

Desktop `editor-latency --detail` commits sharpening 60, luminance 40 and colour 40. Paint commits
that global layer before selecting its brush mask and verifies it in the captured stack. The
`--idle` workload reopens the gesture catalog with Detail preserved, settles and samples 30 seconds
of idle CPU with the worker caches held. Its idle process has no frame captures,
so its private cache bytes and scratch counters are unavailable. Paint and hover use an unlimited
brush, which reads no input pixels: their overlay/coverage figures do not exercise the value-mask
input grid's build or reuse. Use the separate value-mask grid
workload above for that scope. Commit-to-frame and
commit-to-histogram rows describe release. Preserve all of these gaps in the performance task and evidence record.

`editor-performance --lens-only` accepts JPEG or RAW. It prepares one source before measurement,
queries the first eligible profile, freezes its terms and compares exact full renders with Lens
neutral and selected while holding Perspective at +20/-10 and an original-aspect crop at 2.5°.
Each selection sample resets Lens first, so the timed selection must make a durable change rather
than return a no-op. Query, selection, render, a centre-point `render.sample`, serial JPEG export
completion and immediate export cancellation each have their own distribution. Completed files
are removed outside the timed window; cancellation must reach the cancelled terminal state
without leaving a destination or staging file. The report records both render identities,
dimensions, frame hashes, the exact point result, source preservation, scratch high-water and
process resources. Baseline and corrected renders alternate order over the same warm prepared
source. This is a comparison within the current build; it excludes decoding, desktop scheduling,
GPU upload and presentation. Cancellation timing starts at `job.cancel`, after export admission,
and terminal-job polling has a 2 ms interval.

`editor-latency` is the desktop counterpart to `editor-performance`, which measures exact core
rendering over cached sources and so cannot see desktop scheduling, GPU upload or presentation. It writes its own
evidence script, drives the release binary through a background evidence launch, and reads the
timings out of that run's `events.jsonl`. Each measured input is one scripted `slider` step left
open, so the step settles only once the gesture has drained: one input, one `draft.set`, one frame,
with nothing from the previous input still in flight. `slider_draft_set` gives the input's time. A
tick the GPU stage draws ([GPU previews](../design/gpu-preview.md)) is answered by the
`gpu_preview_tick` of the same update, which names its draft and revision and queues no preview job,
and its step settles on that tick rather than on a CPU frame. A tick on the CPU path is answered by
`slider_draft_preview`, which names the preview generation, after the `gpu_preview_tick` that says
why it took that path (`boundary-pending` for a gesture's first tick when no resident boundary has its key, which asks for the boundary;
`compiling`; ...). A tick that holds its frame for a reason that passes (`gpu_preview_tick` with
`path: "held"` and its `reason`) answers its set too, as a GPU input of its revision marked with the
reason: it is presented by the surface's first draw of that revision's plan, a later `gpu` tick of
the same revision answering no set, or, once the hold lasts, by its reference frame
(`gpu_preview_reference`, then that generation's `preview_displayed`). A held input a later input
superseded before either is reported, not failed; a set no tick answers still fails the run.
`held_input_to_presented_frame` and `unheld_input_to_presented_frame` split the inputs by whether
their tick held, `paths.held` counts the held inputs by reason and by how each ended (drawn on the
GPU, presented by its reference, superseded) and `frames` names each one's `held` reason; the
verdict is on all inputs. A CPU frame is presented by the `preview_displayed` of its generation,
the update in which its raster became the photo surface's source. A GPU frame is presented by the
surface's first draw of the plan tagged with the input's draft revision: the surface stamps each
frame it first draws, and the desktop logs the stamp as `surface_frame_drawn` with the draw's own
instant on the run's clock, its path, and its draft and revision or the generation of its CPU
picture; a GPU frame's `evaluation` says what the evaluation in the frame that first drew it did
(`refits`, `rebinds`, `links_run`, `spatial_passes`, `lights_encoded`, `lights_restored`,
`window_texels`, `link_texels`, and `incremental` or `whole` with `reached_texels`, the texels the
links that ran reached, the window's for a whole evaluation; `spatial_texels`, the texels its
spatial passes wrote, where `spatial_passes` counts a pass dispatched over nothing too; and
`refilled`, the links that ran every pass over the whole window on an incremental evaluation, a
mask grown past where their planes were written), which a slow tick is attributed by. Neither is display scanout: the figures are an upper bound on the editor's own work and a
lower bound on what an eye sees. `input_to_presented_frame` pools both paths, which
`gpu_input_to_presented_frame` and `cpu_input_to_presented_frame` split; `input_to_drawn_frame`
times both to the surface's first draw; `gpu_tick_to_drawn_frame` runs from the GPU tick's update to that draw.
The report has no upload row: the photo surface writes its texture in the frame that draws it, so
`render_and_upload` covers a CPU frame's render and hand-over together. `frames` lists every
drained input with its path, reason, draft, revision or generation, its two figures, and what the
frame captured after its step showed: a GPU input's capture must show the GPU path at its own
revision, or the run fails. `paths` counts the inputs by path and the CPU ticks by reason, beside
the whole run's ticks by path, and `compile_queue_before_gesture` the GPU stage's programs handed
and compiled before the first input. `--warm MS` (drag and paint modes, up to 10 s) waits that long after the
preconditions and a paint run's zoom, so a committed stack's programs finish compiling off the interface thread as they
would before a person's next drag; without it the first ticks over a Presence or Detail layer can
take the CPU path as `compiling`. The measured window is
invisible, so nothing in these runs is composited or scanned out at all; the figures cover the
editor's own path to the texture and say nothing about the cost of putting that texture on a
screen. The last scripted value also
releases, so its drafted preview is superseded by the commit — that is the queue cancellation the
report counts — and it is measured through to the `analysis_adopted` of the committed frame, which
is the settled exact histogram, and to that frame's own first `preview_displayed`
(`commit_to_committed_frame`), which is what a person sees on release. A final burst step sends
every value between two ticks to show the driver's coalescing. A RAW temperature or tint drag is
timed like any other: its drafted values are drawn from the planes developed at the committed white
balance, the report counts the CPU frames among them that approximate it in
`approximate_white_balance_frames`, and its releases, which wait
for the mosaic to be redeveloped, show in `commit_to_committed_frame`. An input whose preview job
was refused — logged as `slider_draft_unpreviewed`, a RAW draft whose development is not in memory
because a redevelopment is in flight — has no frame of its own, and a drag with one is refused with
that reason rather than timed. A RAW slider's gesture values start from zero when its range holds
it and from its declared default otherwise (Custom temperature's 6504 K); `--mode burst` takes
`--action`/`--parameter` too. `--lens` selects the first eligible profile through the Lens control,
carrying the assume-uncorrected acknowledgement explicitly. `--perspective` commits +20 horizontal
and -10 vertical before measurement. `--crop DEGREES` commits a straightening 16:9 crop first, so
the measured stack carries the fused geometry resample as well as the colour pass. These flags
apply to drag, commit, burst, paint, hover and crop-start. `--basic` commits a Basic layer
with every field non-neutral first, so each measured frame runs every one of the module's colour
units; over a RAW source it leaves out Temperature and Tint, which are the source development's
there. `--contend N` (drag mode, 1 to 5) queues N `export.write` jobs of the committed stack just
before the first input, which the GPU tile worker streams in tiles on the window's adapter while the
drag draws, as a person's exports run beside their next edit, and reads the
export lane back with an `activity.list` step after the release: the lane runs one job with the rest
waiting, so it is busy from the first export's acceptance to the last one's end, the answer itself
while one still runs. An input sent in that window is contended (`frames[].contended`), and
`contended_input_to_presented_frame` is their figure; a run with none fails. The window spans the
exports' encodes and writes as well as their tiles, and the exported files are removed after the
run. How much of a drag the exports cover depends on the source's size, so `frames[].contended`
says which inputs they covered. Each export's `export_finished` event in the run's
`events.jsonl` carries the tile worker's figures (`tiles`): beside its counts and bytes,
`last_tile` and `tiles_total` split its tiles' time on the worker's thread into `light_ms`,
`upload_ms`, `encode_ms`, `wait_ms` (the wait for its device, an upper bound on the GPU's work) and
`read_ms`. `--idle`, in drag mode, first closes the Performance section
after the release, whose one-second sampler would wake the editor, and runs an `idle` evidence step
in the gesture's own launch: a 4-second settle for the release's committed picture, its picture at
rest (at Fit and below 100% drawn by the GPU in tiles, dissolving in over the view plan's frame) and
its counts, then a 10-second window over which the surface's drawn frames, the views built and the
process's own CPU time are counted (`idle_after_settle`, and its
`idle_after_settle_process_cpu_percent_one_core`, `_drawn_frames` and `_views` rows; the window's
own start counts one frame and one view). The run fails unless the release's picture had settled
before the window: its counts adopted (`analysis_adopted`) and, where the GPU draws the picture at
rest in tiles (Fit and below 100%, without `--reference-renderer`), its first draw
(`gpu_rest_drawn`), each after the release (`slider_draft_commit`). The report times both from the
release (`counts_adopted_ms`, `rest_drawn_ms`) and names the frame the picture at rest dissolved
from (`rest_dissolved_from`). `--idle`,
in drag and commit modes, then reopens the gesture's own committed catalog
and source in an ordinary launch. After the exact histogram is adopted and one second of settling,
it measures CPU time and sampled RSS for thirty seconds with the same Detail, Lens, Perspective, crop and
colour stack. This includes the open Performance section's sampler. The harness then stops the
process; this is no clean-close check. `latency.json` and `resources.json` keep every sample,
scratch high-water and correlated state. Native GPU allocation, when the platform provides it,
and the photo surface's full, retiring and crop-stage texture bytes are captured levels
from the gesture, not idle-process measurements or peaks. The GPU preview stage's own budget is
reported beside them: `gpu_preview_peak_bytes`, the most its slots have held over the run, which is
its high-water, with `last_gpu_preview_in_use_bytes`, `last_gpu_preview_scratch_bytes` (the part
that is the slots' shared scratch pools) and `gpu_preview_budget_bytes`. `measure`
drives no gesture, so it has no GPU preview figures. Surface bytes exclude backend staging;
invisible windows provide no compositor or scanout figures. Missing counters remain null.

`--mode burst` is a wild, undrained drag rather than the drained gesture drag and commit mode
measure: one scripted `slider` step, paced through `interval_ms` at 120 values a second for 3
seconds (360 values, a triangle wave about the field's origin peaking at 40% of the smaller half of
its declared range, on its own step: from 0 to +2 EV, down to -2 EV and back to 0 on an exposure
slider, 6500 K up to 8300 K, down to 4710 K and back on Custom temperature; released at the end) instead of sent all at once, so
the desktop's own gesture round trip decides what reaches the owner exactly as a real fast drag
would. `--samples` is ignored: every burst run
sends the same fixed values. Its `latency.json` keeps the same header fields as drag and commit
(host, binary hashes, launch mode, method, queue counts) and adds a `burst` object: `scripted_values`
and `sent_values` (the paced driver's own `slider_step_value` events, which count a value the core
coalesces away as scripted rather than measured), `draft_sets` and `preview_jobs` (the core's own
real-time coalescing of that pace), `presented_frames` (every `preview_displayed` and every first
draw of a GPU tick's plan over the run, drafted and committed alike), `gpu_frames` and `cpu_frames`
(the drafted inputs that reached the screen, by the path that drew them), `cancelled_exact` (`preview_exact_cancelled` events: full-resolution
phases a newer request superseded, which carry no frame). Its figures are rows: `presented_fps` (`presented_frames` divided by
the seconds from the first `slider_step_value` to the last of them), `staleness_ms` (each presented
drafted frame's own `slider_draft_set` time to its presentation, paired by generation or by GPU
draft revision exactly as drag mode pairs them), `frame_gap_ms` and `max_gap_ms` (the intervals between
consecutive presented drafted frames), the GPU counters `draw_encoded_frames`,
`photo_texture_writes` and `photo_upload_bytes`, and the sampled resources.
With `--zoom PERCENT --moving-pan`, the same paced tick also moves the photo scrollable on a path
across and back over the image. Without `--moving-pan`, a zoomed burst holds a fixed viewport. The moving-pan
report counts `slider_step_pan` events alongside the captured surface GPU counters. A burst
still measures adoption rather than scanout; multiple adoptions can occur before one draw.

`--zoom PERCENT` sets the view before the measured gesture.

`--mode paint` measures a **paint** gesture instead of a slider, because a stroke is not a field patch
and the slider modes cannot drive one. It builds the recipe the figure is about — one brush mask
of one component, seeded by one stroke, and one masked Basic exposure layer, asserted in the captured
state rather than assumed, plus any requested global Detail, Lens, Perspective and crop — and then paints one stroke
whose positions are handed to the desktop one
per 24 ms in real time: the first tick presses, each later one moves and the last releases, so one
paced step is still one stroke and one history entry. `--samples` is the number of positions, 2 to 1000.
Each position is its own mask `draft.set` and frame: on the CPU path a preview job and its displayed
frame, paired by the generation `mask_draft_preview` carries; drawn on the GPU, the
`gpu_preview_tick` of its own update and the surface's first draw of that tick's plan
(`surface_frame_drawn`), listed in `gpu_samples` with the positions its `draft.set` carried. A
position whose frame a later one superseded is reported as `superseded` rather than averaged away.
`input_to_presented_frame`, the press rows and the position rows count both paths;
`gpu_input_to_presented_frame`, `cpu_input_to_presented_frame` and `gpu_tick_to_drawn_frame` split
them, and the per-phase and quartered phase rows are the CPU frames' own. `latency.json` records the recipe it was painted on, the brush,
the path, the distributions as rows and, in its `load` record, the one-minute load average at the
start, marked `unreliable` above the 8.0 threshold (the end-of-run load is recorded beside it). It exists because the `mask-range` scenario's paint figure is taken on four masked
colour layers, three of whose masks bind the whole stage, and is therefore not a baseline for the
gesture; the pairing itself is one function shared with that scenario so the two cannot drift.
This mode's own paced stroke leaves the step's `settle_between` field unset: it is a controlled,
dedicated run of one host rather than a smoke scenario sharing it with whatever else is running, so
`PAINT_INTERVAL_MS` alone stays the measurement's own definition.

`--mode corrections` measures the Corrections workspace with the same pacing: it enters the mode with `Q`, sets a source with an `⌥`-press so every tick drafts a live repair, paints one stroke of `--samples` positions (2 to 400, 24 ms apart), then drags the new correction's source handle through as many positions. Each position's `correction_draft_set` is paired with its frame (`correction_draft_preview`'s generation on the CPU path, the tick's draw on the GPU path) as `brush_*` and `source_drag_*` rows, and the release to the first committed frame without a draft as `brush_release_to_repaired_frame` and `brush_commit_to_repaired_frame`. The desktop logs `correction_overlay_drawn` for the overlay canvas's first draw after each message while a run logs events, at the draw's own instant (the first draw after an update shows what the update changed, and at most one event is logged per message), and each position is paired with the first such draw at or after it as `brush_position_to_overlay_drawn` and `source_drag_position_to_overlay_drawn`; a run whose log holds none lists input to overlay under `not_measured`. A refused render, commit or press fails the run with its reason. The timing tier runs it on the 24 MP and 60 MP generated JPEGs (`editor-latency-corrections`, `editor-latency-corrections-60mp`), and `full` with a manifest once per manifest source (`editor-latency-corrections-<id>`); the figures are in [performance](../specs/performance.md#corrections-qualified-on-the-m4).

A long trajectory can exceed the bounded 16,384-event diagnostics log before reaching the
1000-position grammar limit. Such runs fail explicitly and provide no final/late timing result.
The masking qualification uses 240- and 400-position holds; capture-bound tests qualify storage
limits separately from native latency. See [masking measurements](../specs/performance.md#native-masking-interaction-qualification).

The separate `input_to_authoritative_mask_coverage` row pairs an accepted draft ID/revision with
the exact coverage that reached the presenter. Reused photograph pixels are never counted as a
new render. `--mode hover` prepares a masked Clarity +50 adjustment by default, arms New Mask and
sends a native path every 16 ms without pressing. It reports cursor geometry, pointer/editor work,
that no point query was asked, coalescing, photo writes and sampled RSS. Use
`--action set-basic --parameter exposure` for a masked +0.5 EV control; `--zoom`, `--crop` and
`--basic` exercise the same route in other views and stacks. Hover takes 1–240 scheduled inputs;
the emitted count is the distribution's sample count.

`--mode crop-start` measures opening a crop draft at Fit. It commits the recipe the flags ask for
(`--detail`, `--lens`, `--perspective`, `--crop`, `--basic`, and `--presence` for a Presence layer with all three fields at 100), opens the
Performance section, settles for 1.5 s, then per sample Starts a crop draft, holds it open for 1.5 s,
cancels it and settles 1.5 s more; `--samples` is 1 to 14 and `--zoom` is refused. The complete
script must remain within the 64-step evidence bound, including all preconditions; fourteen samples
with Lens, Perspective and crop use 63 steps, or 64 with Detail too; additional preconditions need fewer repetitions. From events every binary logs it reads
the Start step's `script_step` to `crop_draft_started` and to the `frame_captured` of that step, which
the editor captures once the crop layer's input stage is on screen, so that figure includes the
window readback. The Performance section's `resources.read` memory and GPU allocation are read from
the frame captured at the end of each hold, beside the settled baseline before the first Start;
`latency.json` also lists each Start's stage frame and the surface's `stage_resident_bytes` where
the binary reports them.

`--mode pick` times a range pick: `--samples` (up to 30) pairs of a whole-frame drag and a click with
the eyedropper armed on an unbound colour range, each from its press to the pick's command sent and
to the overlay adopted for the entry it committed. `latency.json` names the renderer
`mask.sample-input-area` answered with (`area_renderer`); `--reference-renderer` measures the
reference's.

`--mode auto-tone` times Auto tone from its input, the Auto button's action or, with `--shortcut`,
`⌘U` through the key table, to the `analysis_action_answered` event of the entry it committed and to
that entry's first exact frame: a `preview_displayed` that is neither a draft, a proxy nor a zoom's
hand-over, which at Fit on the reference is its exact frame reduced to the view (`frame_reduced` in
each sample), or a `preview_pixels_reused` naming the entry. A warm run zeroes Auto's fields and
sets a distinct Tint before each sample, so every frame is drawn anew while the sample grid stays
cached (the first Auto of each launch, which fills it, is not measured); `--cold` commits a crop
inset a little further instead, so every sample reads a new grid. Warm runs refuse a RAW, whose
Basic refuses Tint. Each sample records the report's grid points and sample bytes; the solve time
is the engine measurement's, as the desktop's answer carries none. `--samples` is 1 to 60, split
over launches to fit the evidence script; `--reference-renderer` measures the reference's.

`--mode minimap` times one drag of the minimap's viewport rectangle at `--zoom` (200% by default):
each of `--samples` moves (40 by default, at most 48) from its pan (`minimap_navigated`) to the
surface's first draw of the view it asked for, the overview's first latency cold and warm (from
`overview_ready`), its retained and peak
GPU and CPU bytes, its build, sweep, upload and reuse counts, process memory and GPU allocation;
`--reference-renderer` measures the reference's overview. A move is drawn one of three ways, which
`drawn` counts: `plan`, the draw of the view plan the GPU was handed for it (`gpu_at_rest`'s
boundary in `surface_frame_drawn`); `frame`, the draw of the CPU frame its preview job rendered
(`preview_displayed`'s generation); or `scroll`, where the surface already holds the whole picture
and the pan only scrolls it, the first draw that placed it at the pan. A scroll draws no new frame,
so the desktop logs `surface_view_drawn` once for each place the surface first draws its picture
at, with the draw's instant (`drawn_ms`) and `origin`, the picture's point at the visible part's
top-left in logical points, rounded: the scroll offset, which matches the pan within a point. A
move that panned nothing, was never drawn, or matched the same frame as the move before it fails
the run rather than giving a figure.

The `mask-range` scenario's own paced stroke, by contrast, sets `settle_between: true` on its
`mask` stroke step: the desktop then holds every position after the first until the position before
it has its own frame on the screen, instead of trusting `STROKE_INTERVAL_MS` alone to outrun the
render pipeline. On a quiet host this changes nothing the eye would notice — the wait is already
satisfied by the time the next tick fires — but on a heavily loaded one (a one-minute load average
of 27 to 48) it stretches the stroke's real time instead of letting a later position supersede a
drafted frame before it ever reaches the screen, which would leave the scenario's `stroke_latency`
check with no pair to measure at all. A fully unpaired stroke still fails the scenario, so a
genuinely broken stroke is caught, and a busy host does not produce one.

On macOS, smoke, hardening, measurement, latency and RAW editor subprocesses always use the same background bundle as `develop --background`, and every one of them that launches the editor passes `--hidden-window`, so the run has neither an activated process nor a window on screen. Reports record `launch_mode`; reproduce through the harness to preserve focus protection. Smoke, `editor-latency` (every mode), `measure` and `hardening` make every editor launch through one envelope, `xtask/src/scenario/launch.rs`, which assembles each argument list, waits on each process through one watch loop (each tool keeps its own poll rate and deadline) and writes the run's `result.json` and `reproduce.md`: `result.json` lists every editor process the run started under `launches`, with its command and exit code, a launch the harness ends itself (an ordinary launch it has finished watching, such as an idle process) listed as `stopped`, and that list is what `verify` counts. Each tool's own report (`latency.json`, `measurements.json`, or `hardening`'s `result.json`) carries one provenance header: `launch_mode`, `platform` (the Rust host triple), `profile` (read from the `debug_assertions` the binary itself reports in its `startup` event), `binary_sha256` and `lockfile_sha256`. A native graphical session is still required. `LUXFORGE_BACKGROUND_BUNDLE_SUFFIX=SUFFIX` (letters, digits and hyphens) gives the run's bundle the identifier `org.luxforge.background-test.SUFFIX`, whose per-application caches, Metal's compiled shaders among them, start empty for a new suffix: the way to launch on a cold shader cache without clearing any cache. Windows and Linux retain direct launches; background behavior is not claimed there. A launch may add environment variables, which `result.json` lists under the launch's `env` and `reproduce.md` repeats: `LUXFORGE_TEST_CAMERAS=1` makes the editor admit the RAW test cameras (`crates/luxforge-raw/data/test-cameras.json`, the synthetic body of `luxforge_testkit::hdr_bracket`), read once at startup and reported as `test_cameras` in its `startup` event; without it the editor refuses their files as it refuses any camera outside the catalog. Only a harness over files a test wrote sets it. Measurement launch times include the temporary bundle and executable copy, so they do not measure normal foreground activation, and with an invisible window they do not include the cost of compositing a visible one either.

That an automated launch never takes the desktop is proven once, not per run: `hardening` reads the frontmost application's pid through LaunchServices (`lsappinfo`, no Automation permission needed) while its abrupt-termination child is running and fails if that pid is the editor's, recording it as `frontmost_pid_while_running`. Every other run relies on the bundle and the hidden window and does not re-measure the desktop, so switching applications or locking the screen during a run does not affect it.

Rules for any UI or image check:

- Capture after the intended generation is rendered, tied to state and logs, with explicit provenance. A PNG's existence is not a pass. At Fit, evidence also waits for any permitted display-bounds refit. Drafts that deliberately defer refitting can be captured at their displayed bounds. An asynchronous readback superseded by newer photo pixels is retried before a frame event or file is published.
- Keep state checks, pixel checks with declared tolerances, UI review and native checks (dialogs, focus, resize, shutdown in a real desktop session) separate.
- Never report a screenshot as taken when capture is unsupported. A skipped or headless run is not native platform verification.
- Only synthetic fixtures in CI and shared artifacts. Routine logs use fixture identifiers, not private paths or EXIF. Keep personal photos in ignored `fixtures/jpg/` or `private/`.
- Record what was measured: host, build profile, fixture hash, backend, warm or cold cache. Native M4 timings are hardware evidence; VM or Xvfb runs are functional evidence only.

## Agent loop

The [agent quickstart](agent-quickstart.md) is the loop: builds, the edit-loop tests, the checks
before hand-off, doc ownership and the hand-off report.

## Packaging

`cargo xtask package` builds an unsigned host development artifact: a ZIP on macOS and Windows or a `.tar.gz` on Linux containing `Luxforge/` with the executable, notices, `build.json` (source revision, dirty state, the reported release, target, profile, binary and lockfile hashes) and `checksums.txt`. The executable of a clean tree embeds its source revision for the [usage statistics build identity](../design/usage-statistics.md#build-identity-and-activation); a dirty tree's embeds none, and its release is `null`. Run smoke against the packaged executable with `--binary`. Packaging is repeatable, not byte-reproducible, and inventory is not a completed license audit. These development macOS bundles are unsigned and not notarized. Tag-build signing is a separate explicit path, and stores remain absent. [Automatic updates](../design/auto-update.md) are built for tag-built releases; their update key and feed are not yet published, so no build updates itself.

Initial public [v0.1 preparation](../design/release-v0.1.md) is planned, with a [task plan](../../tasks/project/release-v0-1.json) and [release notes draft](../releases/v0.1.md). [`cargo xtask release TAG`](releases.md) checks clean synchronized main, runs quick and native watcher checks and pushes one annotated tag; `--dry-run` skips both checks and tag mutation after Git preflight. Tag-triggered builds provide versioned packages with all three binaries, optional explicit macOS signing/notarization and automatic pre-release publication; `package` retains the development behavior above. `release-source` writes the complete corresponding source archive, `release-gate` records a gate's result and `release-verify` checks a packet's readiness ([operator guide](releases.md)); `xtask icon` regenerates the [application icon](../../packaging/icon/README.md) from its SVG. The distribution review and native qualification remain open. Hosted build/signing runs are not claimed. The release targets Apple silicon macOS and both x86-64 and ARM64 Linux. The [hosted Linux checks](#ci) use development packages. Every native release qualification gate remains open. Paid Apple membership is active and signing is set up with Keychain profile `luxforge-notarization`; identity/profile validation remains unrun. A release-tag push publishes a pre-release automatically.

## CI

`.github/workflows/check.yml` calls `platform.yml` once per platform, beside a dependency-policy job
(`cargo xtask audit`). A platform has up to four kinds of job:

- **lint** (x64 Linux): formatting, the offline tooling tests, `check-repository` and Clippy.
- **build**: `cargo xtask test --build-only` builds every test binary once and lists what another
  machine needs to run them; the job hands those files to the test jobs, then runs the native watcher
  gate and the doctests (`cargo xtask test --doc`), which need the build itself.
- **tests**: `cargo xtask test --shard I/N`, one job per shard. Ordinary tests are distributed
  round-robin within each binary. The longest tests share a separate round-robin across binaries
  (`EXPENSIVE` in `xtask/src/check.rs`) so adding a test elsewhere cannot put them all on one
  runner. These hints only affect placement. Each selected test runs on one shard. macOS runs
  its tests in the build job, since a second wait for a runner costs more than sharing them saves. Two photo-sized
  tests that hold every core for minutes (`NIGHTLY` in `xtask/src/check.rs`) run in the nightly and
  hand-started runs only (`--nightly`); each shard says what it left out and names its tests of 5 s
  or more.
- **release**: `editor-acceptance` in release, `package`, whose release build is the optimized
  build, and the platform's packaged-editor checks, with seven-day retention of its artifacts.

| Event | What runs |
| --- | --- |
| Push to a branch | x64 Linux: lint, build, tests |
| Push to `main`, pull request | x64 Linux and macOS arm64, release included, and the dependency policy |
| Nightly, or started by hand (**Actions → Build and verify → Run workflow**) | The same, arm64 Linux and the nightly tests |
| Tag push | The release workflow alone |

Hosted runners are shared by the whole account, macOS ones above all, so a branch holds only the
machines that answer it soonest. Superseded runs on the same ref are cancelled, except on `main`,
where each platform finishes its running check and then takes only the newest queued push, so Linux
never waits for a macOS runner. A newer push replaces only a macOS check that is still waiting its turn, never
one that has been handed to GitHub's runners.

If GitHub cannot assign a Mac runner, [Retry unclaimed macOS jobs](../../.github/workflows/retry-macos.yml)
can request up to two [reruns of the failed jobs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)
in the same run. A read-only job verifies that each unsuccessful job was a Mac build or
release with no runner, no steps and GitHub's runner acquisition error. An ordinary test or
build failure stops automatic retries. Only the isolated retry job has `actions: write`.
It has no checkout, consumes no artifacts and checks the attempt and the tip of `main`
again before requesting the rerun. This keeps the original nightly selection and the
results of jobs that already passed. The retry applies only to pushes to `main` and
scheduled or manually started verification on `main`. A cancelled run stays cancelled.

**The owner's Linux machine.** `tools/branch-check BRANCH [lint|tests]` runs the Linux lint, build and
test jobs' commands in warm checkouts on a machine that keeps them
([agent quickstart](agent-quickstart.md#checking-a-branch-on-mish)). It is started by hand over SSH.
The repository is public, so that machine is not registered as a GitHub runner, where a pull request
could run code on it.

**Warm builds.** On hosted runners `tools/ci-setup` installs the pinned Rust toolchain alongside
the Linux packages and waits for both to succeed. Each platform's lint, test build and release jobs
restore their own Cargo and native outputs. Only `main` saves snapshots. A cold build seeds its
cache. When the core, workspace manifest, lockfile, Cargo configuration or toolchain changes, a
new snapshot can replace the starting point once per UTC hour per job and platform. Smaller edits
wait for a new UTC day, and an unchanged checkout needs no upload. The repository's caches
share 10 GB. Hosted builds disable rustc incremental
compilation to keep the snapshots small enough to reuse across jobs. Local development and
`tools/branch-check` keep incremental compilation.

Cargo judges a workspace file by its
modification time, and a checkout dates every file now, so `tools/warm_target.py` records each tracked
file's hash beside the build and, after a restore, gives unchanged files an old time and changed files,
and directories whose listing changed, the current one. Cargo then rebuilds what changed and what
depends on it. The key holds the runner image, the compilers, the SDK and the month, so every month
starts from nothing and stale outputs do not pile up. The release job runs the same optimized
`xtask` executable for acceptance, packaging and smoke checks. Packaging still builds the editor
and CLI with their own dependency features and embeds the current clean revision.
Panics name their line without debug
information, so CI builds none (`CARGO_PROFILE_DEV_DEBUG=0`). The extended-corpus and dependency-policy
workflows still cache dependencies alone, with the pinned `Swatinem/rust-cache`.

Windows CI is disabled; Windows support will come later. A hosted job is compilation and functional evidence of what it ran and what it ran on, never native desktop or GPU acceptance, which only a native machine gives ([pillar 5](../../AGENTS.md#pillars), [GPU-first](../design/gpu-first.md#the-contract)). The release gate, `cargo xtask gpu-qualification`, needs a native GPU and runs on the owner's machines, never on a hosted runner. Each release job records the graphics adapters it had with the packaged editor's `--gpu-adapters` (`artifacts/gpu-adapters*.jsonl`), and every rendered run records the adapter that drew each launch in `result.json` (`launches[].adapter`, with its `device_type`).

| Lane or machine | What runs | What it proves | What it never proves |
| --- | --- | --- | --- |
| Linux CI, no adapter (`ubuntu-24.04` and `ubuntu-24.04-arm`) | The build and test jobs (slow tests, doctests, native watchers and the golden-fixture test included, `luxforge-cli`'s `json_cli` owner journeys among them); in the release job, `editor-acceptance` in release; each with every Vulkan and EGL driver hidden from the loaders (`VK_DRIVER_FILES`, `VK_ICD_FILENAMES`, `__EGL_VENDOR_LIBRARY_FILENAMES`); then, with the same drivers hidden, `--gpu-adapters` must find no adapter, or the lane fails | The reference renderer's own tests, the catalog owner, the headless `luxforge-json` and the owner journeys, with no graphics adapter at all | Anything of the GPU: its tests skip, saying so, and a skip is not a pass |
| Linux CI, software adapter (the release job, after packaging) | Mesa's lavapipe installed; with `WGPU_BACKEND=vulkan`, `--gpu-adapters` must find only `Cpu` adapters; then ten smoke scenarios against the packaged binary under Xvfb, the small renderer smoke (`empty`, `load`, `replacement`, `invalid`, `repeated`, `alternating`), `histogram`, `gpu-identity`, `gpu-preview` and `no-gpu-render`, each with `smoke --editor-software-adapter`, so every launch passes `--software-adapter` and draws through the GPU stage on lavapipe, which the editor otherwise refuses until the software adapter is adopted; every launch's recorded adapter must be `Cpu`; the runtime imports are recorded | The rendered journeys, the GPU stage's programs and the GPU-preview path, and the reference renderer as the no-GPU fallback, functionally, on a software Vulkan rasterizer | Native GPU behaviour, performance or tolerance: lavapipe runs on the CPU, so no figure or GPU-against-reference comparison from it is GPU evidence; nor what a software-only host draws by default, which the unit tests and the container run below prove |
| macOS CI (`macos-15`, a hosted VM) | The build and test jobs, native watchers included; `editor-acceptance` in release and packaging, with its optimized build, in the release job; `--gpu-adapters` records whatever adapter the VM exposes | The reference renderer's tests, the owner thread and the build on macOS arm64 | Any GPU result: macOS has no software Metal, a VM's paravirtual Metal device is not native, and no rendered scenario runs |
| Windows CI | Disabled | Nothing | Anything on Windows |
| The owner's M4 Pro, native | Every tier on Metal, the rendered scenarios and the GPU tests on its own adapter, and timing on a quiet host | Native GPU evidence on Apple silicon with its driver, which each run's recorded adapter names | Windows or Linux GPU behaviour |
| An arm64 Linux container on the M4 (Docker Desktop, Mesa lavapipe, no GPU passed through) | The drag-tick benchmark on lavapipe, its own release build in the container ([software adapters](../specs/performance.md#software-adapters)); and, under Xvfb, the `load` scenario as a launch starts by default and `gpu-preview`, `gpu-identity`, `histogram` and `no-gpu-render` with `--editor-software-adapter`, as the CI lane runs them, which pass there | What the GPU path costs on a software rasterizer running on the M4's cores, against the reference renderer's frame on the same cores: the measurement the software adapter's adoption is decided on. That a software-only host draws the reference by default (`launch_renderer` `software-adapter-not-adopted`, the status bar's "Reference renderer") and the GPU stage on lavapipe when asked (the session's GPU record with `software: true`, "Software GPU preview"), functionally | A typical PC's figures (the M4's cores are faster than most), Windows' WARP, or any GPU evidence |
| A Windows or Linux machine with a GPU, native, when one is available | The rendered scenarios and the GPU tests on its adapter | Native GPU evidence for that adapter and driver, recorded with the hardware | Any other machine |

The scenario list is written out in the workflow because `smoke --list` says which scenarios need a supplied RAW but not which run on software Vulkan. The GPU-stage journeys use small fixtures: `large24` and `large60` stay in native rendered verification, where photo-sized GPU correctness belongs. The `no-gpu-render` journey uses its 24 MP reference-renderer fixture. Each of the lane's ten scenarios runs even if an earlier one fails; a failed journey or a successful journey that does not record only `Cpu` adapters fails the lane at the end. Artifacts from every attempted journey are retained. The repeated-open check correlates the retained source version, upload count and ready GPU boundary, allowing the first capture to show the reference while that same boundary compiles.

The software lane sets Mesa's `GALLIVM_PERF=nopt` to skip LLVM optimization of cold
shaders. It is functional evidence with that compiler setting, never a timing qualification.
`smoke --editor-software-adapter` gives ordinary scenario launches at least 300 seconds,
matching the editor's scripted-evidence deadline and retaining longer scenario deadlines.
A captured software GPU frame's time must be finite,
nonnegative and below 120 seconds, with its status text and timing record still correlated;
native frames retain the five-second plausibility bound. Pixel, state and adapter checks
remain required.

The [hosted checks](https://github.com/Willyham/luxforge/actions/runs/52737231479) pass on macOS,
x86-64 Linux and ARM64 Linux, including native watcher delivery, release acceptance and packaging.
Both [x86-64](https://github.com/Willyham/luxforge/actions/runs/52737231479/job/163221270662)
and [ARM64](https://github.com/Willyham/luxforge/actions/runs/52737231479/job/163221270689)
Linux pass the no-adapter checks and all ten rendered scenarios against the packaged editor.
Each launch records a CPU adapter running Vulkan. These results cover software rendering.
Native Windows and Linux desktop and GPU checks remain open on the [roadmap](../plan.md).

Check the results for the revision you are testing. Locally, `cargo xtask doctor` lists
the adapters a built release editor sees through the same `--gpu-adapters` command.

### Lens edge annotations

`lens-qualification` reads the existing RAW manifest reader and an annotation file with `{"format":1,"sources":[{"id":"manifest-id","edges":[[[x,y],...],...]}]}`. Coordinates are full-resolution content pixel centres before optional recipe geometry. Each marked photo needs at least three edges with at least five points each. A corrected edge must have at most 25% of the original maximum orthogonal line-fit deviation and at most 3 px after normalization to a 6,048-px long side. An empty `sources` array exercises selection and export for every manifest photo while reporting edge quality untested. It does not qualify missing photographs or fabricate edges. Outputs include the query, frozen selection, mapping descriptor, export result and unchanged source hash.
