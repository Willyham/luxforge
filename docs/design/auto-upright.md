# Auto upright and Full upright

Status: implemented; verified on synthetic lines and tried on fourteen photographs, some of them also skewed by known amounts. Its success rate on a larger set is not measured.

**Auto upright**, under the Perspective sliders, stands up converging verticals, as when a camera is tilted up at a building. It sets Vertical, and Rotate so that the uprights stand upright as well as parallel, and leaves Horizontal alone. **Full upright** beside it also levels what recedes to one side, as on a wall seen from an angle, and sets all three. Each is one undoable entry. Lightroom's Upright, in its Vertical and Full modes, is the reference for what the buttons do; the values are not fitted to it. When a photograph has no lines the search can find, or finds the wrong ones, [Guided upright](guided-upright.md) takes them drawn.

## Commands

`edit.auto-upright {asset_id, mutation}` and `edit.full-upright {asset_id, mutation}` are [analysis actions](modules-and-api.md#analysis-actions) of `luxforge.perspective`. The first writes `vertical` and `rotate`, the second `horizontal` too. `query.auto-upright {asset_id, entry_id?}` and `query.full-upright` answer the same fields and commit nothing. A photograph that is already square gets zeros. One without an upright line long enough is refused with the reason `no-upright-lines`. Perspective belongs to one photograph, so presets and pasted settings leave the actions out.

A crop straightened by hand keeps its angle. The queries answer for the stage Perspective makes, and the actions take the crop's angle from `rotate`, so the uprights stand upright as the crop shows them. A crop whose angle leaves more than Rotate's 10° is refused.

## Method

The query reads the stage the Perspective layer receives, so orientation and lens correction are included and the values already set are not: pressing it twice changes nothing. The stage is reduced by block means to at most 1024 on its long side, off the catalog owner, and its edges are the ones [Auto straighten](auto-straighten.md) reads.

1. For each candidate Vertical from −80 to 80, every near-upright edge's place and tilt are carried through the correction that value would make.
2. The corrected edges vote for lines at each tilt they could share, up to 6° from upright. A value's score is the sum over its lines of the votes above a floor of 8% of the height, raised to the power 1.5 so that several uprights outweigh the single longest.
3. Small values and small tilts are preferred, tilts the more cheaply, so a single leaning line reads as a tilted camera and not as convergence.
4. The best value wins if it does at least a tenth better than no correction; otherwise Vertical is 0. A score too small for real uprights, which trees and grass can reach, is refused as no upright lines. Rotate takes back the tilt the uprights share.
5. Full goes on with the near-level edges. A keystone across the uprights leaves them parallel at the tilt they had, so one unknown is left: its strength, searched from −100 to 100 for the longest lines square to the uprights, by the same score, preference and floor. When the levels do not ask for one, Full answers what Auto does.

A wall that needs more than Horizontal's 100 is squared as far as that goes. A building that shows two sides has levels that recede both ways, and Full squares the side with the longer lines.

## Outstanding

- Measuring them on a larger set of natural photographs
