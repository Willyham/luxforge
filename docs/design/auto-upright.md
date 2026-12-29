# Auto upright

Status: implemented; verified on synthetic lines and tried on fourteen photographs, four of them also tilted by known amounts. Its success rate on a larger set is not measured.

**Auto upright**, under the Perspective sliders, stands up converging verticals, as when a camera is tilted up at a building. It sets Vertical and leaves Horizontal alone, in one undoable entry. Lightroom's Upright, in its Vertical mode, is the reference for what the button does; the values are not fitted to it.

## Command

`edit.auto-upright {asset_id, mutation}` is an [analysis action](modules-and-api.md#analysis-actions) of `luxforge.perspective` that writes `vertical`. `query.auto-upright {asset_id, entry_id?}` answers the same `vertical` and commits nothing. A photograph whose uprights are already parallel gets 0. One without an upright line long enough is refused with the reason `no-upright-lines`. Perspective belongs to one photograph, so presets and pasted settings leave the action out.

## Method

The query reads the stage the Perspective layer receives, so orientation and lens correction are included and the values already set are not: pressing it twice changes nothing. The stage is reduced by block means to at most 1024 on its long side, off the catalog owner, and its edges are the ones [Auto straighten](auto-straighten.md) reads, near vertical only.

1. For each candidate Vertical from −80 to 80, every edge's place and tilt are carried through the correction that value would make.
2. The corrected edges vote for lines at each tilt they could share, up to 6° from upright. A value's score is the sum over its lines of the votes above a floor of 8% of the height, raised to the power 1.5 so that several uprights outweigh the single longest.
3. Small values and small tilts are preferred, tilts the more cheaply, so a single leaning line reads as a tilted camera and not as convergence.
4. The best value wins if it does at least a tenth better than no correction; otherwise the answer is 0. A score too small for real uprights, which trees and grass can reach, is refused as no upright lines.

The shared tilt is not corrected: Auto beside Straighten levels it.

## Outstanding

- Measuring it on natural photographs
- Horizontal convergence and the tilt found together, which [Guided upright](guided-upright.md) does from drawn lines
