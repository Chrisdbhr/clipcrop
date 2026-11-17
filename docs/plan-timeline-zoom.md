# Timeline zoom + maximized window

## Goal

Zoom the timeline with the mouse wheel, anchored at the pointer, with a ruler and grid
lines that make the current scale obvious. The window starts maximized.

## Model

One source of truth: the visible time window.

```js
state.view = { start: 0, end: 0 };   // seconds; end = 0 means "whole video"
```

`end = 0` is the reset state, so nothing has to be recomputed when a clip opens or the
duration changes. Everything that converts time to pixels goes through two functions:

```js
function viewSpan() { return state.view.end > 0 ? state.view.end - state.view.start : duration(); }
function viewStart() { return state.view.end > 0 ? state.view.start : 0; }
function timeToPx(t) { return ((t - viewStart()) / viewSpan()) * track.clientWidth; }
function pxToTime(px) { return viewStart() + (px / track.clientWidth) * viewSpan(); }
function zoomFactor() { return duration() / viewSpan(); }
```

`timeToPx` keeps its current contract (pixels inside `#track`; callers still add the 10 px
`#track` offset), so `renderBands`, the handles and the playhead need no changes.

## Zoom

Wheel over `#timeline`, `{ passive: false }`, `preventDefault()`.

```js
const MIN_SPAN = 0.2;                     // 200 ms across the timeline = max zoom
const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
const factor = Math.exp(delta * 0.0018);  // wheel down zooms out
```

Anchor: the time under the pointer must stay under the pointer.

```js
const anchorPx = clamp(event.clientX - rect.left, 0, rect.width);
const anchorTime = pxToTime(anchorPx);
const span = clamp(viewSpan() * factor, MIN_SPAN, duration());
let start = anchorTime - (anchorPx / rect.width) * span;
start = clamp(start, 0, duration() - span);   // slide back inside the video
state.view = { start, end: start + span };
```

At full zoom out `span === duration()` and `state.view` returns to `{ start: 0, end: 0 }`.

## Pan

- **Shift+wheel**: `start += delta * span / width * 2`, clamped.
- **Drag on the ruler**: pointerdown on `#ruler` starts a pan; pointermove shifts the view by
  the pixel delta. The ruler is a new strip, so it does not compete with the track gestures
  (left/right trim, middle scrub, Shift+drag new area).
- **Auto-follow while playing**: when zoomed in and the playhead leaves the window, move the
  window so the playhead sits at 15% from the left (or 85% when seeking backwards). Only when
  `state.playing` and `span < duration()`.

## Ruler, grid and zoom badge

New markup inside `#timeline`:

```html
<div id="ruler"></div>     <!-- ticks + labels, top strip -->
<div id="grid"></div>      <!-- faint vertical lines across the body -->
<div id="zoomBadge" title="Clique para ver o vídeo inteiro">1.0×</div>
```

Tick step picked from a fixed ladder so labels never collide:

```js
const TICK_STEPS = [0.1, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800];
const MIN_LABEL_PX = 64;
const step = TICK_STEPS.find((s) => s * (width / span) >= MIN_LABEL_PX) || TICK_STEPS.at(-1);
```

- Major tick every `step`, minor every `step / 5` when that is at least 8 px apart.
- Label format: `m:ss` when `step >= 1`, `m:ss.d` when `step < 1`.
- Grid line per major tick, `rgba(255,255,255,0.05)`, so the zoom level is readable even
  between labels.
- Badge shows `zoomFactor().toFixed(1) + '×'`; clicking it resets (`state.view = {start:0,end:0}`).

`#timeline` gets `overflow: hidden` so bands outside the window are clipped instead of
painting over the page.

## Maximized window

`tauri/src/lib.rs`, in the `WebviewWindowBuilder` chain: `.maximized(true)`.

Hidden uitest windows keep `visible(false)`; whether `is_maximized()` reports true for a
hidden window has to be measured. If it does not, call `window.maximize()` in `setup` and
assert that instead. Measure before claiming.

## Adjustments in existing code

| Location | Change |
| --- | --- |
| `timelineTimeAt` | `viewStart() + fraction * viewSpan()` |
| `onTimelinePointerDown` | `pxPerSecond = width / viewSpan()`; marker x from `viewStart()` |
| `bandWidthPx`, `renderBandTip` | use `viewSpan()` and `viewStart()` |
| `renderTimeline` | also `renderRuler()` and `renderGrid()` |
| `openPath` | `state.view = { start: 0, end: 0 }` after `probe` |
| `HINTS.timeline` | add "roda do mouse dá zoom · Shift+roda move · clique no × volta ao vídeo inteiro" |
| `--uitest` | new checks, below |

Zoom is **not** saved in the project file: it is a view state, and a clip that opens already
zoomed in looks broken.

## Tests (`--uitest`)

1. `wheel zoom keeps the pointer time fixed` — dispatch `WheelEvent` at 25% of the track,
   `deltaY: -240`; the time under that pixel stays within one frame.
2. `zoom shrinks the visible span` — span after zoom < duration, and `zoomFactor() > 1`.
3. `ruler ticks appear and stay apart` — at least 2 labelled ticks, consecutive labels
   >= 64 px apart.
4. `zoom out returns to the whole video` — wheel back and click the badge; `state.view.end === 0`.
5. `shift+wheel pans` — start moves, span unchanged.
6. `bands are clipped to the view` — after zooming into the second half, area 1's band has a
   negative `left` and the timeline clips it (`overflow: hidden`).
7. `window starts maximized` — `getCurrentWindow().isMaximized()`, or the setup log line if
   the hidden window reports false.

## Order

1. `state.view` + `timeToPx`/`pxToTime`/`viewSpan`, adjust the four call sites, keep the old
   behaviour at `end = 0` — tests stay green.
2. Wheel zoom + clamping.
3. Ruler, grid, badge, CSS, `overflow: hidden`.
4. Shift+wheel pan + ruler drag pan + auto-follow.
5. Maximized window, measured.
6. `--uitest` checks, README, release, publish.
