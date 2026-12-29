# Guided upright

Status: implemented; verified on synthetic lines and generated photographs. Not tried on natural photographs or on the Mac.

**Guided upright**, beside Auto upright under the Perspective sliders, corrects a photograph by lines the person draws along edges that should be upright or level. It sets Horizontal, Vertical and Rotate together. Lightroom's Guided Upright is the reference for the gesture; the values are not fitted to it.

## Drawing

The button enters Perspective's canvas mode, a [`draw-lines`](modules-and-api.md) canvas. A drag on the photograph draws a line, a drag from a line's end moves that end, and a right-click on a line removes it. The first line changes nothing. From the second on, up to four, every change corrects the photograph at once, as one undoable entry named Guided upright. The lines are held on the content, so they stay on the edges they were drawn along while the correction moves them. They belong to the desktop: leaving the mode or the photograph drops them, and the recipe holds the three values only. Removing lines until fewer than two are left keeps the last correction.

## Command

`edit.guided-upright {asset_id, mutation, lines}` takes `lines` as their ends in turn, four to eight `[x, y]` positions as fractions of the content stage's width and height. The host carries them to the stage Perspective receives, through orientation and lens correction and not through the values already set, so sending the same lines twice changes nothing. A crop straightened by hand keeps its angle, and the lines are squared as it shows them. An odd number of positions, a line shorter than a hundredth of the long side and lines that need more than the sliders reach are each refused with their reason.

## Method

A line nearer vertical than level is an upright, and any other is a level. Each gives one equation: its tilt from its axis is zero after the keystone and the turn. Horizontal, Vertical and Rotate are found together by Gauss–Newton steps, with a very small preference for small values, so where two lines leave a choice the least correction wins: a leaning pair of parallel uprights is turned, not skewed. A value that reaches its limit stays there while the others make up for it, and the lines are refused when one of them would still lean by more than 1°. The keystones are rounded to whole numbers and the turn is then found again for them, to a twentieth of a degree.

Four lines no correction squares together, as when they were drawn loosely, are met as nearly as the three values can.

## Rotate

Rotate turns the photograph about its centre after the keystone, −10° to 10°, positive clockwise. It exists beside the crop's Straighten because a correction found from lines needs its turn in the same step, on the same fixed canvas and without touching the crop. Its map, cover zoom and carry are in [Lens and perspective correction](lens-and-perspective.md).

## Outstanding

- Trying it on natural photographs
- Auto upright finding the turn and Horizontal as well
