# Editor performance

## Where work can be shared

The [performance workloads](../specs/performance.md) cover launch, Select, preparation,
Develop, analysis, rendering and export. A gain in one stage applies to that stage alone.
Measure the time saved on the path a person or API caller uses, including the work left
when a cache hits and the cost of a rebuild when inputs change.

- **Select** can reuse the ordered items of a fresh photo view. The owner checks both the
  session and the catalog, returns a new revision and still requests any missing previews.
  Filter changes can use the same compact metadata. A collapsed stack or a separate
  original with a stack badge needs its relationships rebuilt by the ordinary
  [catalog evaluation](catalog.md). The table size limit must also hold for large catalogs.
  The owner can also reuse the latest [facet counts](catalog.md) for the same source,
  filter and requested columns, with a separate limit of 256 KiB for their value storage.
  Above the compact table limit, an actual request for counts can also use the next
  view's scan to refresh those columns when only the filter changes. This requires
  evidence that all values fit for that source. No further refresh follows until
  another request uses the counts.
- **Auto tone** maps the full sample grid in row order. With no earlier processing to
  observe positions, the GPU can derive the boundary from just the requested texels.
  A repeat with a different white balance can share a grid. Reusing a solve also requires
  the same forward model. [Auto tone](auto-tone.md) defines both identities, the shared
  byte limit and the paths for earlier edits, paged sources and fallback. On a JPEG
  following a spatial layer, the reference must sample the precision an active
  colour run receives, even if a candidate Basic layer has yet to be inserted.
  A fresh solve after reopening must match the one that made the edit.
- **Area sampling** reads bands of whole blocks. Independent reference rows and
  disjoint block means can use the existing render pool. Each mean must still visit
  every pixel in its block in row order and divide by the actual pixel count at the
  edges. A GPU band has no neighbour picks to answer and can give its pixels directly
  to the caller. The reference can decode an upright JPEG before the first layer
  through the ordinary sRGB table after validating the stage. Keep the same band
  limit and the whole-region retry on a renderer change.
- **Preparation and rendering** keep source orientation, reduction order, interpolation
  and quantisation exact on the reference. The GPU can specialise a fixed kernel and
  select the Dehaze light threshold by digits. Export reads a mapped tile straight into
  the destination band. The [processing rules](efficiency.md#photo-preparation-and-rendering)
  and [GPU preview design](gpu-preview.md) describe these paths.

## Constraints

- Follow the [performance rules](../engineering/performance-rules.md). Keep the owner and UI
  free of frame work. Do not add timers, device waits on the UI, unbounded queues, caches or
  frame copies. Preserve the existing budgets and stale-result checks.
- Preserve the [GPU contract](gpu-first.md) for the display, reads, counts and exports. A
  shortcut must preserve the same stages and recorded renderer. Keep all points in an analysis
  grid, in order, with the same coordinates and clipping. Preserve the exact CPU reference.
- Never write to an original. Use isolated catalogs, generated inputs and background-only
  native journeys. Keep private photo inputs on their host. Scope Linux and Metal results
  separately. Keep release profile and measurement definitions fixed on both sides.
- A scripted capture of a busy analysis control or a merge in progress can hold one reply
  until the frame is saved. The worker still runs at its own speed. Ordinary controls and
  timing measurements have no such wait. To capture long work, a script can time the
  start of a background reference export against the Performance panel's regular samples.
  A real sample must still list the running job.
- No change to public commands, formats, recipes, history or disabled-provider behaviour.
  Do not change a gate, quality setting or sample count to get a better result.

## Acceptance

Compare the same operation on the same inputs in release. Use photo-sized inputs or a
large generated catalog. Identify host, build, load, cache state, distribution and exclusions.
Compare catalog answers, sample coordinates, clipping flags and reference buffers exactly.
Hold all GPU outputs to their declared tolerances. Correlate rendered journeys with the
entry, generation, event log and captured state. Report failed and skipped checks separately
and include the [review checklist](../engineering/performance-rules.md#review-checklist)
in the hand-off.
