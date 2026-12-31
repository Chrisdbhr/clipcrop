// ClipCrop — frontend.
//
// The webview owns the preview (a real <video> element), the crop rectangle and the timeline.
// Rust owns ffmpeg: probe, autocrop and export. Geometry rules mirror clipcrop-core::crop_math
// (even numbers, minimum 16, clamp to frame) and are cross-checked by --uitest.

const tauri = window.__TAURI__;
const invoke = tauri.core.invoke;

const MIN_CROP = 16;

/** Aspect ratios offered as guides while resizing the crop. */
const RATIOS = [
  { name: '16:9', value: 16 / 9 },
  { name: '4:3', value: 4 / 3 },
  { name: '1:1', value: 1 },
  { name: '9:16', value: 9 / 16 },
];

/** Relative distance from a ratio that still snaps to it. */
const SNAP_TOLERANCE = 0.05;

/** How many edits the undo stack keeps. */
const HISTORY_LIMIT = 100;

// ------------------------------------------------------------------ state

const state = {
  media: null,          // MediaInfo from Rust
  whisper: null,        // { available, detail, model, language }
  // Every area is an independent clip: a rectangle plus its own time range and captions.
  // `crop`, `trimIn`, `trimOut` and `subtitles` below are accessors for the active one.
  areas: [{ id: 1, crop: { x: 0, y: 0, w: 16, h: 16 }, trimIn: 0, trimOut: 0, subtitles: null }],
  active: 0,
  nextAreaId: 2,
  hover: null,          // 'video' | 'timeline' | null — decides the hint line
  hoverBand: -1,        // area under the pointer on the timeline, for Ctrl-to-delete
  ctrlDown: false,      // Ctrl held: a click on a band would delete it
  shiftDown: false,     // Shift held: a drag on a band moves it instead of creating one
  busy: false,
  playing: false,
  // The picture keeps moving until the user presses stop: playback loops inside the active area
  // and resumes after actions that pause it (switching areas, exporting, transcribing).
  autoPlay: true,
  // Bumped on every start, so a stale requestAnimationFrame loop cannot double up with a new one.
  playToken: 0,
  // When set, playback runs freely to this second instead of looping inside the active area.
  // A middle click outside every area uses it, so the click plays where it landed.
  playTo: null,
  // 'mp4' or 'gif' while an export runs, so the progress line names the right job.
  exportFormat: 'mp4',
  // Where the caption block sits, as a fraction of the crop height. `null` uses the default for
  // the aspect (58% on anything narrower than 16:9, 90% on a wide frame). Dragged on the preview.
  captionY: null,
  // Region copied over the picture. `source` is in display pixels, `dest` is in canvas pixels
  // (relative to the crop), so the overlay keeps its place in the output when the crop changes.
  overlay: null,          // { enabled, source: {x,y,w,h}, dest: {x,y,w,h} }
  background: 'black',    // 'black' | 'blur' — fills the margin when the crop leaves the picture
  // Frozen stage mapping while dragging a crop/overlay outside the picture: the view must not
  // zoom out under the pointer mid-drag.
  fitOverride: null,
  // Project persistence: the sidecar file is only written once the current video is fully loaded,
  // so opening a clip cannot overwrite its saved areas with the default one.
  projectReady: false,
  projectPath: '',
  projectWrite: Promise.resolve(),
  projectSaveFailed: false,
  // Timer that asks ffmpeg for a still while a slow video is still opening.
  posterTimer: 0,
  drag: null,           // { kind, handle, startCrop, originX, originY, startTrim }
  guide: null,          // { rect, handle, centre, active } while resizing the crop
  lastCropPointer: null, // last pointer position during a crop drag, for modifier changes
  pendingBefore: null,  // snapshot taken when a drag starts, committed on release
  playhead: 0,          // authoritative playhead for drawing, ahead of a pending seek
  lastSeek: 0,
  seekTimer: 0,
  // Visible time window of the timeline, in seconds. `end: 0` means "the whole video", so a new
  // clip needs no recompute and the reset state is the absence of a zoom.
  view: { start: 0, end: 0 },
};

/** The area being edited. */
function area() {
  return state.areas[state.active] || state.areas[0];
}

// The rest of the UI talks about "the crop" and "the selection"; with several areas that always
// means the active one. Accessors keep a single source of truth instead of a copy to sync.
for (const key of ['crop', 'trimIn', 'trimOut', 'subtitles']) {
  Object.defineProperty(state, key, {
    configurable: true,
    get: () => area()[key],
    set: (value) => { area()[key] = value; },
  });
}

// ------------------------------------------------------------------ dom

const el = (id) => document.getElementById(id);
const video = el('video');
const videoBlur = el('videoBlur');
const canvasFill = el('canvasFill');
const stage = el('stage');
const cropbox = el('cropbox');
const cropLabel = el('cropLabel');
const ghosts = el('ghosts');
const newAreaBox = el('newArea');
const overlaySrcBox = el('overlaySrc');
const overlayDstBox = el('overlayDst');
const overlayPreview = el('overlayPreview');
const subtitlePreview = el('subtitlePreview');
const captionZone = el('captionZone');
const timeline = el('timeline');
const track = el('track');
const ruler = el('ruler');
const grid = el('grid');
const zoomBadge = el('zoomBadge');
const bands = el('bands');
const bandTip = el('bandTip');
const inHandle = el('inHandle');
const outHandle = el('outHandle');
const playhead = el('playhead');
const guides = el('guides');
const guideEls = Array.from(guides.querySelectorAll('.guide'));
const statusText = el('statusText');
const hintKeys = el('hintKeys');

const ui = {
  open: el('btnOpen'),
  play: el('btnPlay'),
  mute: el('btnMute'),
  volume: el('volume'),
  prev: el('btnPrev'),
  next: el('btnNext'),
  reset: el('btnReset'),
  settings: el('btnSettings'),
  settingsOverlay: el('settingsOverlay'),
  settingsMenu: el('settingsMenu'),
  settingsClose: el('btnSettingsClose'),
  settingsInfo: el('settingsInfo'),
  openLog: el('btnOpenLog'),
  shell: el('chkShell'),
  save: el('btnSave'),
  saveGif: el('btnSaveGif'),
  transcribe: el('btnTranscribe'),
  subtitleMode: el('subtitleMode'),
  subtitleStale: el('subtitleStale'),
  primaryAudio: el('primaryAudio'),
  audioWrap: el('audioWrap'),
  overlay: el('chkOverlay'),
  blur: el('chkBlur'),
  cancel: el('btnCancel'),
  encoder: el('encoder'),
  areaLabel: el('lblArea'),
  duration: el('lblDuration'),
  output: el('lblOutput'),
  mediaLabel: el('lblMedia'),
  progressWrap: el('progressWrap'),
  progress: el('progress'),
  hint: el('hint'),
  opening: el('opening'),
  openingPhase: el('openingPhase'),
  openingName: el('openingName'),
  openingFill: el('openingFill'),
};

// ------------------------------------------------------------------ geometry (mirrors crop_math)

const evenDown = (v) => (v <= 0 ? 0 : Math.floor(v / 2) * 2);

/** Even floor that accepts negatives, for canvas coordinates outside the picture. */
const evenDownSigned = (v) => (Number.isFinite(v) ? Math.floor(v / 2) * 2 : 0);

/** Longest side the export uses; mirrors `MAX_OUTPUT_SIDE` in clipcrop-core::crop_math. */
const MAX_OUTPUT_SIDE = 1920;
const evenUp = (v) => (v <= MIN_CROP ? MIN_CROP : Math.ceil(v / 2) * 2);

function clampCrop(r, frame) {
  const maxW = Math.max(2, evenDown(frame.w));
  const maxH = Math.max(2, evenDown(frame.h));
  const w = Math.min(Math.max(evenDown(r.w), Math.min(MIN_CROP, maxW)), maxW);
  const h = Math.min(Math.max(evenDown(r.h), Math.min(MIN_CROP, maxH)), maxH);
  const x = Math.min(Math.max(evenDown(r.x), 0), Math.max(0, maxW - w));
  const y = Math.min(Math.max(evenDown(r.y), 0), Math.max(0, maxH - h));
  return { x, y, w, h };
}

/**
 * Clamp for a crop that may leave the picture, mirroring `clamp_canvas` in crop_math.
 *
 * Size is free; the rectangle only has to keep [`MIN_CROP`] pixels overlapping the frame on each
 * axis, so it stays reachable instead of drifting fully off screen.
 */
function clampCanvasCrop(r, frame) {
  const w = Math.max(MIN_CROP, evenDown(r.w));
  const h = Math.max(MIN_CROP, evenDown(r.h));
  const minX = MIN_CROP - w;
  const maxX = evenDown(frame.w - MIN_CROP);
  const minY = MIN_CROP - h;
  const maxY = evenDown(frame.h - MIN_CROP);
  const x = minX <= maxX
    ? Math.min(Math.max(evenDownSigned(r.x), minX), maxX)
    : evenDown((frame.w - w) / 2);
  const y = minY <= maxY
    ? Math.min(Math.max(evenDownSigned(r.y), minY), maxY)
    : evenDown((frame.h - h) / 2);
  return { x, y, w, h };
}

function fullFrame(frame) {
  return clampCrop({ x: 0, y: 0, w: frame.w, h: frame.h }, frame);
}

/** Largest 9:16 rectangle centred in the frame — the shape short-form video wants. */
function defaultCrop(frame) {
  const target = 9 / 16;
  const fw = Math.max(2, evenDown(frame.w));
  const fh = Math.max(2, evenDown(frame.h));

  let w, h;
  if (fw / fh > target) {
    h = fh;
    w = evenDown(fh * target);
  } else {
    w = fw;
    h = evenDown(fw / target);
  }

  return clampCrop(
    {
      x: evenDown((fw - w) / 2),
      y: evenDown((fh - h) / 2),
      w: Math.max(MIN_CROP, w),
      h: Math.max(MIN_CROP, h),
    },
    frame,
  );
}

function isFullFrame(crop, frame) {
  return crop.x === 0 && crop.y === 0 && crop.w === evenDown(frame.w) && crop.h === evenDown(frame.h);
}

function withAspect(r, frame, aspect, anchor, outside = false) {
  if (!(aspect > 0)) return (outside ? clampCanvasCrop : clampCrop)(r, frame);
  const widthDrives = anchor === 'w' || anchor === 'e' ? false
    : anchor === 'n' || anchor === 's' ? true
    : r.w / Math.max(1, r.h) >= aspect;

  let w = r.w, h = r.h;
  if (widthDrives) h = Math.max(MIN_CROP, Math.round(w / aspect));
  else w = Math.max(MIN_CROP, Math.round(h * aspect));
  w = evenUp(w);
  h = evenUp(h);

  let x = r.x, y = r.y;
  if (anchor.includes('w')) x = r.x + r.w - w;
  if (anchor.includes('n')) y = r.y + r.h - h;
  return (outside ? clampCanvasCrop : clampCrop)({ x, y, w, h }, frame);
}

/** Applies an aspect ratio keeping the rectangle's centre fixed (Alt-drag). */
function withAspectCentered(r, frame, aspect, outside = false) {
  if (!(aspect > 0)) return (outside ? clampCanvasCrop : clampCrop)(r, frame);
  let w = r.w;
  let h = r.h;
  if (w / Math.max(1, h) >= aspect) h = Math.max(MIN_CROP, Math.round(w / aspect));
  else w = Math.max(MIN_CROP, Math.round(h * aspect));
  w = evenUp(w);
  h = evenUp(h);

  const centreX = r.x + r.w / 2;
  const centreY = r.y + r.h / 2;
  return (outside ? clampCanvasCrop : clampCrop)(
    { x: Math.round(centreX - w / 2), y: Math.round(centreY - h / 2), w, h },
    frame,
  );
}

function resizeCrop(start, frame, handle, dx, dy, aspect, fromCentre = false, outside = false) {
  let left = start.x, top = start.y;
  let right = start.x + start.w, bottom = start.y + start.h;

  // Centre resize (the default) moves the opposite edge by the same amount; holding Alt anchors
  // the opposite edge instead, the way a plain corner drag behaves.
  if (handle.includes('w')) { left += dx; if (fromCentre) right -= dx; }
  if (handle.includes('e')) { right += dx; if (fromCentre) left -= dx; }
  if (handle.includes('n')) { top += dy; if (fromCentre) bottom -= dy; }
  if (handle.includes('s')) { bottom += dy; if (fromCentre) top -= dy; }

  if (right - left < MIN_CROP) {
    if (fromCentre) {
      const centre = (left + right) / 2;
      left = Math.round(centre - MIN_CROP / 2);
      right = left + MIN_CROP;
    } else if (handle.includes('w')) {
      left = right - MIN_CROP;
    } else {
      right = left + MIN_CROP;
    }
  }
  if (bottom - top < MIN_CROP) {
    if (fromCentre) {
      const centre = (top + bottom) / 2;
      top = Math.round(centre - MIN_CROP / 2);
      bottom = top + MIN_CROP;
    } else if (handle.includes('n')) {
      top = bottom - MIN_CROP;
    } else {
      bottom = top + MIN_CROP;
    }
  }

  const clamp = outside ? clampCanvasCrop : clampCrop;
  const r = clamp({ x: left, y: top, w: right - left, h: bottom - top }, frame);
  if (!(aspect > 0)) return r;
  return fromCentre
    ? withAspectCentered(r, frame, aspect, outside)
    : withAspect(r, frame, aspect, handle, outside);
}

function moveCrop(start, frame, dx, dy, outside = false) {
  return (outside ? clampCanvasCrop : clampCrop)(
    { x: start.x + dx, y: start.y + dy, w: start.w, h: start.h },
    frame,
  );
}

function outputSize(crop) {
  const w = Math.max(2, evenDown(crop.w));
  const h = Math.max(2, evenDown(crop.h));
  // Same ceiling as the export: a 4K crop is posted at 1080p at most.
  const longest = Math.max(w, h);
  if (longest <= MAX_OUTPUT_SIDE) return { w, h };
  const scale = MAX_OUTPUT_SIDE / longest;
  return {
    w: Math.max(2, evenDown(w * scale)),
    h: Math.max(2, evenDown(h * scale)),
  };
}

/** True when the active crop has pixels outside the source picture. */
function cropOutside() {
  if (!state.media) return false;
  const crop = state.crop;
  return crop.x < 0 || crop.y < 0
    || crop.x + crop.w > state.media.displayWidth
    || crop.y + crop.h > state.media.displayHeight;
}

function numberOr(value, fallback) {
  const n = Number(value);
  return Number.isFinite(n) ? n : fallback;
}

/**
 * Where the overlay copy goes, in display coordinates: the canvas (crop) origin plus the
 * canvas-relative destination.
 */
function overlayDestRect(overlay = state.overlay) {
  const crop = state.crop;
  return {
    x: crop.x + overlay.dest.x,
    y: crop.y + overlay.dest.y,
    w: overlay.dest.w,
    h: overlay.dest.h,
  };
}

/** A sensible first overlay: a 16:9-ish region at the top-left of the picture, copied to the top
 * of the output. The user drags both boxes to the real facecam and place. */
function defaultOverlay() {
  const frame = {
    w: state.media ? state.media.displayWidth : 1920,
    h: state.media ? state.media.displayHeight : 1080,
  };
  const crop = state.media ? state.crop : { x: 0, y: 0, w: frame.w, h: frame.h };
  const sw = Math.max(MIN_CROP, evenDown(frame.w * 0.22));
  const sh = Math.max(MIN_CROP, evenDown(sw * 9 / 16));
  const source = clampCrop({ x: 24, y: 24, w: sw, h: sh }, frame);
  const dest = clampCrop(
    {
      x: Math.round((crop.w - source.w) / 2),
      y: 24,
      w: source.w,
      h: source.h,
    },
    { w: Math.max(MIN_CROP, crop.w), h: Math.max(MIN_CROP, crop.h) },
  );
  return { enabled: false, source, dest };
}

/** Validates a saved overlay against the current picture and canvas, dropping garbage. */
function sanitizeOverlay(raw, frame, crop) {
  if (!raw || !raw.source || !raw.dest) return null;
  const source = clampCrop(
    {
      x: numberOr(raw.source.x, 0),
      y: numberOr(raw.source.y, 0),
      w: numberOr(raw.source.w, MIN_CROP),
      h: numberOr(raw.source.h, MIN_CROP),
    },
    frame,
  );
  const dest = clampCrop(
    {
      x: numberOr(raw.dest.x, 0),
      y: numberOr(raw.dest.y, 0),
      w: numberOr(raw.dest.w, MIN_CROP),
      h: numberOr(raw.dest.h, MIN_CROP),
    },
    { w: Math.max(MIN_CROP, crop.w), h: Math.max(MIN_CROP, crop.h) },
  );
  return { enabled: !!raw.enabled, source, dest };
}

// ------------------------------------------------------------------ time helpers

function formatTime(seconds) {
  const s = Number.isFinite(seconds) && seconds > 0 ? seconds : 0;
  const totalMs = Math.round(s * 1000);
  const minutes = Math.floor(totalMs / 60000);
  const secs = Math.floor((totalMs % 60000) / 1000);
  const millis = totalMs % 1000;
  return `${String(minutes).padStart(2, '0')}:${String(secs).padStart(2, '0')}.${String(millis).padStart(3, '0')}`;
}

function parseTime(text) {
  const trimmed = String(text ?? '').trim().replace(',', '.');
  if (!trimmed) return null;
  const parts = trimmed.split(':');
  if (parts.length > 3) return null;
  let total = 0;
  for (const part of parts) {
    if (!part.length) return null;
    const value = Number(part);
    if (!Number.isFinite(value) || value < 0) return null;
    total = total * 60 + value;
  }
  return total;
}

const fps = () => (state.media && state.media.fps > 0 ? state.media.fps : 25);
const duration = () => (state.media ? state.media.duration : 0);

function snapToFrame(seconds) {
  const f = fps();
  return Math.max(0, Math.round(seconds * f) / f);
}

function clampTime(seconds) {
  const d = duration();
  if (d <= 0) return Math.max(0, seconds);
  return Math.min(Math.max(seconds, 0), d);
}

// ------------------------------------------------------------------ history (undo / redo)

const history = { undo: [], redo: [] };

function snapshot() {
  return {
    areas: state.areas.map((a) => ({
      id: a.id,
      crop: { ...a.crop },
      trimIn: a.trimIn,
      trimOut: a.trimOut,
      subtitles: a.subtitles,
    })),
    overlay: state.overlay
      ? {
          enabled: state.overlay.enabled,
          source: { ...state.overlay.source },
          dest: { ...state.overlay.dest },
        }
      : null,
    background: state.background,
    active: state.active,
    playhead: state.playhead,
  };
}

function sameSnapshot(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

function record(before) {
  if (!before || sameSnapshot(before, snapshot())) return;
  history.undo.push(before);
  if (history.undo.length > HISTORY_LIMIT) history.undo.shift();
  history.redo.length = 0;
  saveProjectNow();
}

/** Captures the state before a drag; the release commits it only if something changed. */
function beginEdit() {
  if (!state.media) return;
  state.pendingBefore = snapshot();
}

function endEdit() {
  const before = state.pendingBefore;
  state.pendingBefore = null;
  record(before);
}

/** Runs a one-shot edit (key, button, field) as a single undoable step. */
function withHistory(mutate) {
  if (!state.media) return;
  const before = snapshot();
  mutate();
  record(before);
}

function applySnapshot(s) {
  state.areas = s.areas.map((a) => ({ ...a, crop: { ...a.crop } }));
  state.overlay = s.overlay
    ? {
        enabled: s.overlay.enabled,
        source: { ...s.overlay.source },
        dest: { ...s.overlay.dest },
      }
    : null;
  state.background = s.background || 'black';
  state.active = Math.min(Math.max(s.active, 0), state.areas.length - 1);
  state.playhead = s.playhead;
  state.guide = null;
  state.fitOverride = null;
  renderGuides();
  renderAll();
  requestSeek(state.playhead);
  saveProjectNow();
}

function undo() {
  if (!state.media || history.undo.length === 0) {
    setStatus('Nada para desfazer.');
    return;
  }
  history.redo.push(snapshot());
  applySnapshot(history.undo.pop());
  setStatus('Desfeito.');
}

function redo() {
  if (!state.media || history.redo.length === 0) {
    setStatus('Nada para refazer.');
    return;
  }
  history.undo.push(snapshot());
  applySnapshot(history.redo.pop());
  setStatus('Refeito.');
}

function resetHistory() {
  history.undo.length = 0;
  history.redo.length = 0;
  state.pendingBefore = null;
}

// ------------------------------------------------------------------ status

function setStatus(text, isError = false) {
  statusText.textContent = text;
  statusText.classList.toggle('error', isError);
}

/** Sends one line to the Rust log. Logging must never break the UI. */
function logFrontend(level, message) {
  try {
    invoke('log_frontend', { level, message: String(message) });
  } catch {
    /* the log is best-effort */
  }
}

window.addEventListener('error', (event) => {
  logFrontend('error', `${event.message} @ ${event.filename}:${event.lineno}:${event.colno}`);
});

window.addEventListener('unhandledrejection', (event) => {
  const reason = event.reason;
  logFrontend('error', `unhandled rejection: ${reason && reason.message ? reason.message : reason}`);
});

// ------------------------------------------------------------------ layout

/** Empty space kept around the picture and crop, so edge handles stay reachable. */
const STAGE_MARGIN = 24;

/** The rect the video actually occupies inside the stage (object-fit: contain).
 *
 * The view also has to fit a crop that leaves the picture, so the union of the two is what gets
 * fitted; the video then shrinks to leave room for the extra canvas and the overlay.
 */
function fittedRect() {
  const box = stage.getBoundingClientRect();
  if (!state.media) return { x: 0, y: 0, w: box.width, h: box.height, scale: 1 };
  if (state.fitOverride) return state.fitOverride;

  const vw = state.media.displayWidth;
  const vh = state.media.displayHeight;
  if (vw <= 0 || vh <= 0) return { x: 0, y: 0, w: box.width, h: box.height, scale: 1 };

  const crop = state.crop;
  const minX = Math.min(0, crop.x);
  const minY = Math.min(0, crop.y);
  const maxX = Math.max(vw, crop.x + crop.w);
  const maxY = Math.max(vh, crop.y + crop.h);

  const scale = Math.max(0.0001, Math.min(
    Math.max(1, box.width - STAGE_MARGIN * 2) / Math.max(1, maxX - minX),
    Math.max(1, box.height - STAGE_MARGIN * 2) / Math.max(1, maxY - minY),
  ));

  return {
    x: (box.width - (maxX - minX) * scale) / 2 - minX * scale,
    y: (box.height - (maxY - minY) * scale) / 2 - minY * scale,
    w: vw * scale,
    h: vh * scale,
    scale,
  };
}

/** Caption geometry for a crop, mirroring `caption_layout` in clipcrop-core::whisper. */
function captionLayoutFor(crop) {
  const aspect = crop.h > 0 ? crop.w / crop.h : 0;
  // Only 16:9 or wider keeps a lower third; everything narrower is short-form.
  const shortForm = aspect < 16 / 9 - 1e-6;
  return {
    shortForm,
    anchor: shortForm ? 0.58 : 0.9,
    fontSize: Math.max(shortForm ? 24 : 20, Math.round(crop.h * (shortForm ? 0.04 : 0.045))),
    marginX: Math.round(crop.w * (shortForm ? 0.08 : 0.05)),
  };
}

/** Fraction of the crop height where the caption block sits. */
function captionAnchor() {
  return state.captionY ?? captionLayoutFor(state.crop).anchor;
}

/** Draws the draggable caption band, above the crop box so it is always grabbable. */
function renderCaptionZone() {
  if (!state.media || ui.subtitleMode.value === 'none') {
    captionZone.hidden = true;
    return;
  }
  const fit = fittedRect();
  const crop = state.crop;
  const layout = captionLayoutFor(crop);
  const height = layout.fontSize * 1.7;
  const y = crop.y + captionAnchor() * crop.h;

  captionZone.hidden = false;
  captionZone.style.left = `${fit.x + (crop.x + layout.marginX) * fit.scale}px`;
  captionZone.style.width = `${Math.max(8, (crop.w - layout.marginX * 2) * fit.scale)}px`;
  captionZone.style.top = `${fit.y + (y - height / 2) * fit.scale}px`;
  captionZone.style.height = `${Math.max(8, height * fit.scale)}px`;
  captionZone.classList.toggle('dragging', !!state.drag && state.drag.kind === 'captionY');
}

/** Moves the caption band to the pointer and redraws the preview. */
function onCaptionZonePointerDown(event) {
  if (!state.media || event.button !== 0) return;
  event.preventDefault();
  event.stopPropagation();
  state.drag = { kind: 'captionY', startY: captionAnchor() };
  try { captionZone.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
  renderCaptionZone();
}

function onCaptionZonePointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'captionY') return;
  event.stopPropagation();
  const point = stagePoint(event.clientX, event.clientY);
  const crop = state.crop;
  const fraction = crop.h > 0 ? (point.y - crop.y) / crop.h : 0.5;
  state.captionY = Math.min(Math.max(fraction, 0.05), 0.95);
  renderCaptionZone();
  renderSubtitlePreview();
}

function onCaptionZonePointerUp(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'captionY') return;
  event.stopPropagation();
  state.drag = null;
  try { captionZone.releasePointerCapture(event.pointerId); } catch { /* already released */ }
  renderCaptionZone();
  if (Math.abs(captionAnchor() - drag.startY) > 1e-4) applyCaptionAnchor();
}

/** Rewrites the ASS of every captioned area so the burned text moves with the band. */
async function applyCaptionAnchor() {
  const y = captionAnchor();
  for (const area of state.areas) {
    if (!area.subtitles || !area.subtitles.ass) continue;
    try {
      const text = await invoke('set_caption_y', { path: area.subtitles.ass, captionY: y });
      area.subtitles.assText = text;
      area.subtitles.parsed = null;
    } catch (err) {
      logFrontend('warn', `caption anchor failed for ${area.subtitles.ass}: ${err}`);
    }
  }
  renderSubtitlePreview();
  saveProjectNow();
}

function renderCrop() {
  if (!state.media) {
    cropbox.hidden = true;
    ghosts.hidden = true;
    captionZone.hidden = true;
    canvasFill.hidden = true;
    videoBlur.hidden = true;
    overlaySrcBox.hidden = true;
    overlayDstBox.hidden = true;
    overlayPreview.hidden = true;
    if (!videoBlur.paused) videoBlur.pause();
    return;
  }
  const fit = fittedRect();
  // The stage mapping can shrink the picture to make room for a crop that leaves it; the video
  // element must follow that mapping instead of object-fit filling the whole stage.
  video.style.left = `${fit.x}px`;
  video.style.top = `${fit.y}px`;
  video.style.width = `${Math.max(1, fit.w)}px`;
  video.style.height = `${Math.max(1, fit.h)}px`;
  cropbox.hidden = false;
  cropbox.style.left = `${fit.x + state.crop.x * fit.scale}px`;
  cropbox.style.top = `${fit.y + state.crop.y * fit.scale}px`;
  cropbox.style.width = `${Math.max(1, state.crop.w * fit.scale)}px`;
  cropbox.style.height = `${Math.max(1, state.crop.h * fit.scale)}px`;

  const ratio = state.guide && state.guide.active ? `${state.guide.active} · ` : '';
  const position = `${state.active + 1}/${state.areas.length}`;
  cropLabel.textContent = `${position} · ${ratio}${state.crop.w}×${state.crop.h} @ ${state.crop.x},${state.crop.y}`;

  renderCanvasFill(fit);
  renderOverlayBoxes(fit);
  renderGhosts(fit);
  renderCaptionZone();
}

/** Sizes and places one stage rectangle from display-space pixels. */
function setBoxRect(node, fit, rect) {
  node.style.left = `${fit.x + rect.x * fit.scale}px`;
  node.style.top = `${fit.y + rect.y * fit.scale}px`;
  node.style.width = `${Math.max(1, rect.w * fit.scale)}px`;
  node.style.height = `${Math.max(1, rect.h * fit.scale)}px`;
}

/**
 * Fills the part of the canvas that the picture does not cover.
 *
 * Both layers sit under the video, so they are only visible in the margin: black is a plain div,
 * blur is a duplicate video scaled to cover the crop exactly like the export filter.
 */
function renderCanvasFill(fit) {
  const outside = cropOutside();
  const blur = state.background === 'blur';
  const rect = {
    x: fit.x + state.crop.x * fit.scale,
    y: fit.y + state.crop.y * fit.scale,
    w: state.crop.w * fit.scale,
    h: state.crop.h * fit.scale,
  };

  canvasFill.hidden = !outside || blur;
  videoBlur.hidden = !outside || !blur;

  if (canvasFill.hidden) {
    canvasFill.style.cssText = '';
  } else {
    canvasFill.style.left = `${rect.x}px`;
    canvasFill.style.top = `${rect.y}px`;
    canvasFill.style.width = `${Math.max(1, rect.w)}px`;
    canvasFill.style.height = `${Math.max(1, rect.h)}px`;
  }

  if (videoBlur.hidden) {
    if (!videoBlur.paused) videoBlur.pause();
  } else {
    videoBlur.style.left = `${rect.x}px`;
    videoBlur.style.top = `${rect.y}px`;
    videoBlur.style.width = `${Math.max(1, rect.w)}px`;
    videoBlur.style.height = `${Math.max(1, rect.h)}px`;
    syncBlurVideo();
  }
}

/** True when the blurred fill should be rendering. */
function blurActive() {
  return !!(state.media && state.background === 'blur' && cropOutside());
}

/** Keeps the blurred copy close enough to the picture; it is blurred, so a few frames of drift
 * would never show, but a seek needs an explicit jump. */
function syncBlurVideo(force = false) {
  if (!blurActive()) {
    if (!videoBlur.paused) videoBlur.pause();
    return;
  }
  if (videoBlur.readyState >= 1) {
    if (force || Math.abs(videoBlur.currentTime - video.currentTime) > 0.3) {
      try { videoBlur.currentTime = video.currentTime; } catch { /* metadata not ready */ }
    }
  }
  if (state.playing) {
    if (videoBlur.paused) videoBlur.play().catch(() => {});
  } else if (!videoBlur.paused) {
    videoBlur.pause();
  }
}

/** Same preview file on both elements, so the blurred fill always matches the picture. */
function setPreviewSource(src) {
  video.src = src;
  videoBlur.src = src;
}

function renderOverlayBoxes(fit) {
  const overlay = state.overlay;
  const show = !!(state.media && overlay && overlay.enabled);
  overlaySrcBox.hidden = !show;
  overlayDstBox.hidden = !show;
  overlayPreview.hidden = !show;
  if (!show) return;

  setBoxRect(overlaySrcBox, fit, overlay.source);
  const dest = overlayDestRect(overlay);
  setBoxRect(overlayDstBox, fit, dest);
  setBoxRect(overlayPreview, fit, dest);
  overlaySrcBox.querySelector('.olabel').textContent =
    `overlay · origem ${overlay.source.w}×${overlay.source.h}`;
  overlayDstBox.querySelector('.olabel').textContent =
    `overlay · destino ${overlay.dest.w}×${overlay.dest.h}`;
  drawOverlayPreview();
}

/** Draws the source region into the destination rect, so the copy is visible before exporting. */
function drawOverlayPreview() {
  const overlay = state.overlay;
  if (!state.media || !overlay || !overlay.enabled) {
    overlayPreview.hidden = true;
    return;
  }
  if (video.readyState < 2 || video.videoWidth <= 0) return;

  const dest = overlay.dest;
  // The preview is displayed at stage scale; an internal copy capped near screen size is plenty
  // and keeps the per-frame draw cheap even on a 4K source.
  const scale = Math.min(1, 960 / Math.max(1, dest.w, dest.h));
  const cw = Math.max(2, Math.round(dest.w * scale));
  const ch = Math.max(2, Math.round(dest.h * scale));
  if (overlayPreview.width !== cw || overlayPreview.height !== ch) {
    overlayPreview.width = cw;
    overlayPreview.height = ch;
  }

  const source = overlay.source;
  const context = overlayPreview.getContext('2d');
  context.clearRect(0, 0, cw, ch);
  try {
    context.drawImage(
      video,
      source.x, source.y, source.w, source.h,
      0, 0, cw, ch,
    );
  } catch {
    /* a frame that is not ready yet; the next tick tries again */
  }
}

/** Outlines of the areas that are not active; the active one owns the handles. */
function renderGhosts(fit) {
  const others = state.areas
    .map((a, index) => ({ area: a, index }))
    .filter((entry) => entry.index !== state.active);

  ghosts.hidden = others.length === 0;
  while (ghosts.children.length > others.length) ghosts.lastChild.remove();
  while (ghosts.children.length < others.length) {
    const node = document.createElement('div');
    node.className = 'ghost';
    node.appendChild(document.createElement('span')).className = 'tag';
    ghosts.appendChild(node);
  }

  others.forEach((entry, slot) => {
    const node = ghosts.children[slot];
    node.dataset.index = String(entry.index);
    node.style.left = `${fit.x + entry.area.crop.x * fit.scale}px`;
    node.style.top = `${fit.y + entry.area.crop.y * fit.scale}px`;
    node.style.width = `${Math.max(1, entry.area.crop.w * fit.scale)}px`;
    node.style.height = `${Math.max(1, entry.area.crop.h * fit.scale)}px`;
    node.querySelector('.tag').textContent = String(entry.index + 1);
  });
}

/** Ghost rectangles for each offered ratio, anchored the same way the drag is. */
function renderGuides() {
  const guide = state.guide;
  if (!guide || !state.media) {
    guides.hidden = true;
    return;
  }

  const fit = fittedRect();
  const frame = { w: state.media.displayWidth, h: state.media.displayHeight };
  guides.hidden = false;

  for (const element of guideEls) {
    const name = element.dataset.r;
    const ratio = RATIOS.find((r) => r.name === name);
    if (!ratio) continue;

    // A centre drag grows from the middle, so the ghosts must too.
    const rect = guide.centre
      ? withAspectCentered(guide.rect, frame, ratio.value, !!guide.outside)
      : withAspect(guide.rect, frame, ratio.value, guide.handle, !!guide.outside);
    element.style.left = `${fit.x + rect.x * fit.scale}px`;
    element.style.top = `${fit.y + rect.y * fit.scale}px`;
    element.style.width = `${Math.max(1, rect.w * fit.scale)}px`;
    element.style.height = `${Math.max(1, rect.h * fit.scale)}px`;
    element.classList.toggle('active', guide.active === name);
  }
}

/** The smallest window the timeline can show: 200 ms across the whole width. */
const MIN_VIEW_SPAN = 0.2;

/** Start of the visible window, in seconds. */
function viewStart() {
  return state.view.end > 0 ? state.view.start : 0;
}

/** Length of the visible window, in seconds. */
function viewSpan() {
  return state.view.end > 0 ? state.view.end - state.view.start : duration();
}

/** How much the timeline is magnified: 1 is the whole video. */
function zoomFactor() {
  const span = viewSpan();
  return span > 0 ? duration() / span : 1;
}

/** Width of the track in pixels. Falls back to the layout rect while the window is hidden. */
function trackWidth() {
  return track.clientWidth || track.getBoundingClientRect().width || 1;
}

/** Seconds to pixels on the timeline, at the current width and zoom. */
function timeToPx(t) {
  const span = viewSpan();
  return span > 0 ? ((t - viewStart()) / span) * trackWidth() : 0;
}

/** Pixels inside `#track` back to seconds, at the current zoom. */
function pxToTime(px) {
  return viewStart() + (px / trackWidth()) * viewSpan();
}

/** Shows a time window, clamped to the video, and redraws everything that depends on it. */
function setView(start, span) {
  const total = duration();
  if (total <= 0) {
    state.view = { start: 0, end: 0 };
    return;
  }
  const wanted = Math.min(Math.max(span, MIN_VIEW_SPAN), total);
  if (wanted >= total - 0.001) {
    // Full width: back to the canonical "no zoom" state.
    state.view = { start: 0, end: 0 };
    renderTimeline();
    return;
  }
  const from = Math.min(Math.max(start, 0), total - wanted);
  state.view = { start: from, end: from + wanted };
  renderTimeline();
}

/** Back to the whole video. */
function resetView() {
  state.view = { start: 0, end: 0 };
  renderTimeline();
}

function renderTimeline() {
  if (!state.media) {
    timeline.hidden = true;
    bandTip.hidden = true;
    return;
  }
  timeline.hidden = false;

  renderBands(timeToPx);
  renderRuler();

  inHandle.style.left = `${10 + timeToPx(state.trimIn)}px`;
  outHandle.style.left = `${10 + timeToPx(state.trimOut)}px`;
  playhead.style.left = `${10 + timeToPx(state.playhead)}px`;
  renderSubtitlePreview();
}

// ------------------------------------------------------------------ ruler

/** Candidate label intervals, in seconds, coarsest first from the top of the zoom range. */
const TICK_STEPS = [0.1, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800];

/** How far apart two labels must be before they stop being readable. */
const MIN_LABEL_PX = 64;

/** Last ruler state drawn, so the 60 fps redraw does not rebuild the same ticks. */
let rulerKey = '';

/** Label for a tick: `m:ss` normally, `m:ss.d` once the window is shorter than a few seconds. */
function tickLabel(seconds, step) {
  const total = Math.max(0, seconds);
  const min = Math.floor(total / 60);
  const sec = total - min * 60;
  if (step < 1) {
    return `${min}:${sec.toFixed(1).padStart(4, '0')}`;
  }
  return `${min}:${String(Math.round(sec)).padStart(2, '0')}`;
}

/** Draws the ruler ticks and the vertical grid lines that make the zoom level readable. */
function renderRuler() {
  const width = trackWidth();
  const span = viewSpan();
  if (width <= 0 || span <= 0) {
    ruler.replaceChildren();
    grid.replaceChildren();
    zoomBadge.textContent = '1.0×';
    rulerKey = '';
    return;
  }

  // The ruler only changes when the window or the width does: skip the rebuild on every frame.
  const key = `${width}|${viewStart().toFixed(4)}|${span.toFixed(4)}`;
  if (key === rulerKey) return;
  rulerKey = key;

  const perSecond = width / span;
  const step = TICK_STEPS.find((s) => s * perSecond >= MIN_LABEL_PX) || TICK_STEPS[TICK_STEPS.length - 1];
  const minorStep = step / 5;
  const minorPx = minorStep * perSecond;
  const from = viewStart();
  const to = from + span;

  const nodes = [];
  const lines = [];

  if (minorPx >= 8) {
    const first = Math.ceil(from / minorStep) * minorStep;
    for (let t = first; t <= to + 1e-9; t += minorStep) {
      const node = document.createElement('div');
      node.className = 'tick minor';
      node.style.left = `${timeToPx(t)}px`;
      nodes.push(node);
    }
  }

  const firstMajor = Math.ceil(from / step) * step;
  for (let t = firstMajor; t <= to + 1e-9; t += step) {
    const x = timeToPx(t);
    const node = document.createElement('div');
    node.className = 'tick major';
    node.style.left = `${x}px`;
    const label = document.createElement('span');
    label.className = 'tick-label';
    label.textContent = tickLabel(t, step);
    node.appendChild(label);
    nodes.push(node);

    const line = document.createElement('div');
    line.className = 'grid-line';
    line.style.left = `${x}px`;
    lines.push(line);
  }

  ruler.replaceChildren(...nodes);
  grid.replaceChildren(...lines);
  zoomBadge.textContent = `${zoomFactor().toFixed(1)}×`;
  zoomBadge.classList.toggle('zoomed', state.view.end > 0);
}

/** Compact length for a band: milliseconds are kept, the rest is trimmed. */
function shortDuration(seconds) {
  const total = Math.max(0, Math.round(seconds * 1000));
  const ms = total % 1000;
  const totalSeconds = Math.floor(total / 1000);
  const sec = totalSeconds % 60;
  const min = Math.floor(totalSeconds / 60) % 60;
  const hour = Math.floor(totalSeconds / 3600);

  if (hour > 0) {
    return `${hour}:${String(min).padStart(2, '0')}:${String(sec).padStart(2, '0')}.${String(ms).padStart(3, '0')}`;
  }
  if (min > 0) {
    return `${min}:${String(sec).padStart(2, '0')}.${String(ms).padStart(3, '0')}`;
  }
  return `${sec}.${String(ms).padStart(3, '0')}s`;
}

/**
 * Colour hint for a clip length, in seconds.
 *
 * These are editorial suggestions for vertical feeds, not platform limits: YouTube Shorts accepts
 * up to 180 s, Instagram Reels 3 min and TikTok 10 min. A Short that runs long is still valid, it
 * just competes worse. Change the numbers here to move the thresholds.
 */
const LENGTH_WARN = 30;
const LENGTH_LONG = 60;
const LENGTH_OVER = 90;

function lengthClass(seconds) {
  if (seconds > LENGTH_OVER) return 'over';
  if (seconds > LENGTH_LONG) return 'long';
  if (seconds > LENGTH_WARN) return 'warn';
  return '';
}

/** Below this width a band cannot print its own length, so a tooltip takes over. */
const BAND_LABEL_ROOM = 46;

/** Applies the length colour to one band and writes its label. */
function decorateBand(node, seconds, width) {
  node.classList.toggle('warn', seconds > LENGTH_WARN && seconds <= LENGTH_LONG);
  node.classList.toggle('long', seconds > LENGTH_LONG && seconds <= LENGTH_OVER);
  node.classList.toggle('over', seconds > LENGTH_OVER);
  node.querySelector('.band-label').textContent =
    width >= BAND_LABEL_ROOM ? shortDuration(seconds) : '';
}

/** One band per area, plus the one being drawn with Shift+drag. */
function renderBands(toPx) {
  const drawing = state.drag && state.drag.kind === 'areaDrag' ? state.drag : null;
  const total = state.areas.length + (drawing ? 1 : 0);

  while (bands.children.length > total) bands.lastChild.remove();
  while (bands.children.length < total) {
    const node = document.createElement('div');
    node.className = 'band';
    node.appendChild(document.createElement('span')).className = 'band-label';
    bands.appendChild(node);
  }

  state.areas.forEach((a, index) => {
    const node = bands.children[index];
    node.classList.toggle('active', index === state.active);
    node.classList.remove('drawing');
    // Ctrl+hover marks the area a click would delete; Shift+hover marks the one a drag would move.
    node.classList.toggle('deleting', state.ctrlDown && index === state.hoverBand);
    const movable = state.drag && state.drag.kind === 'areaMove'
      ? state.drag.index === index
      : state.shiftDown && index === state.hoverBand;
    node.classList.toggle('moving', movable);
    const width = Math.max(1, toPx(a.trimOut) - toPx(a.trimIn));
    node.style.left = `${10 + toPx(a.trimIn)}px`;
    node.style.width = `${width}px`;
    decorateBand(node, a.trimOut - a.trimIn, width);
  });

  if (drawing) {
    const node = bands.children[total - 1];
    const from = Math.min(drawing.startTime, drawing.endTime);
    const to = Math.max(drawing.startTime, drawing.endTime);
    const width = Math.max(1, toPx(to) - toPx(from));
    node.classList.add('drawing');
    node.classList.remove('active', 'deleting', 'moving');
    node.style.left = `${10 + toPx(from)}px`;
    node.style.width = `${width}px`;
    decorateBand(node, to - from, width);
  }

  updateTimelineCursor();
}

/** Cursor feedback: grab over a movable band, grabbing while it is being dragged. */
function updateTimelineCursor() {
  const moving = !!state.drag && state.drag.kind === 'areaMove';
  timeline.classList.toggle('moving', moving);
  timeline.classList.toggle('move-ready', !moving && state.shiftDown && state.hoverBand >= 0);
}

/** Width of one area's band, in pixels, at the current timeline scale. */
function bandWidthPx(area) {
  const span = viewSpan();
  const width = trackWidth();
  return span > 0 ? ((area.trimOut - area.trimIn) / span) * width : 0;
}

/** Shows the length tooltip when the hovered band is too narrow to print it. */
function renderBandTip() {
  const index = state.hoverBand;
  const target = index >= 0 ? state.areas[index] : null;
  const width = target ? bandWidthPx(target) : 0;

  if (!target || width >= BAND_LABEL_ROOM) {
    bandTip.hidden = true;
    return;
  }

  const left = 10 + timeToPx(target.trimIn) + width / 2;
  bandTip.textContent = shortDuration(target.trimOut - target.trimIn);
  bandTip.style.left = `${left}px`;
  bandTip.hidden = false;
}

function renderFields() {
  const crop = state.crop;
  const length = Math.max(0, state.trimOut - state.trimIn);

  ui.areaLabel.textContent = `Área ${state.active + 1}/${state.areas.length}`;
  ui.duration.textContent = shortDuration(length);
  ui.duration.className = `chip ${lengthClass(length)}`.trim();
  ui.output.textContent = `${crop.w}×${crop.h}`;
  // Say when the export is smaller than the crop, so nobody wonders where the pixels went.
  const out = outputSize(crop);
  ui.output.title = out.w === evenDown(crop.w) && out.h === evenDown(crop.h)
    ? 'Tamanho do corte'
    : `Corte ${crop.w}×${crop.h} · exporta em ${out.w}×${out.h} (máximo ${MAX_OUTPUT_SIDE} px)`;
  ui.subtitleStale.hidden = !subtitlesStale();
  ui.overlay.checked = !!(state.overlay && state.overlay.enabled);
  ui.blur.checked = state.background === 'blur';
}

/** True when the captions were made for a different start, which shifts every line. */
function subtitlesStale() {
  const subtitles = state.subtitles;
  if (!subtitles) return false;
  return Math.abs(subtitles.start - state.trimIn) > 0.05;
}

const HINTS = {
  video: 'Bordas: padrão cresce pelo centro · Alt ancora a borda · Shift trava a proporção · Shift+arraste cria área · Ctrl+clique apaga · R volta ao 9:16 · recorte pode sair do vídeo · overlay: arraste origem e destino',
  timeline: 'Dentro da área: esquerda define o início, direita o fim · fora dela estica a borda · Shift+arraste dentro move a área, fora cria outra · Ctrl+clique apaga · meio toca do ponto clicado · roda dá zoom · Shift+roda move · clique no × volta ao vídeo inteiro',
};

function renderHint() {
  hintKeys.textContent = state.media ? (HINTS[state.hover] || HINTS.timeline) : '';
}

function renderAll() {
  renderCrop();
  renderTimeline();
  renderFields();
  renderHint();
  const has = !!state.media;
  for (const b of [ui.play, ui.prev, ui.next, ui.reset, ui.save, ui.saveGif]) b.disabled = !has || state.busy;
  ui.transcribe.disabled = !has || state.busy || !(state.whisper && state.whisper.available);
  ui.overlay.disabled = !has;
  ui.blur.disabled = !has;
  ui.cancel.hidden = !state.busy;
  ui.play.textContent = state.playing ? '⏹ Parar' : '▶ Play';
  ui.play.classList.toggle('active', state.playing);
  ui.hint.hidden = has || !ui.opening.hidden;
}

// ------------------------------------------------------------------ caption preview

/** "0:00:01.06" → 1.06 */
function assSeconds(text) {
  const parts = String(text).trim().split(':');
  if (parts.length !== 3) return 0;
  return Number(parts[0]) * 3600 + Number(parts[1]) * 60 + Number(parts[2]);
}

/**
 * Reads the ASS we generate back into drawable chunks.
 *
 * The file is ours, so the shape is known: one `\pos(x,y)` per dialogue and a single style. Parsing
 * it here means the preview cannot drift from what ffmpeg will burn — both read the same file.
 */
function parseAss(text) {
  const result = { playResX: 0, playResY: 0, fontSize: 0, chunks: [] };
  for (const line of String(text || '').split(/\r?\n/)) {
    if (line.startsWith('PlayResX:')) result.playResX = Number(line.slice(9));
    else if (line.startsWith('PlayResY:')) result.playResY = Number(line.slice(9));
    else if (line.startsWith('Style: ClipCrop,')) result.fontSize = Number(line.split(',')[2]);
    else if (line.startsWith('Dialogue:')) {
      const fields = line.split(',');
      if (fields.length < 10) continue;
      const body = fields.slice(9).join(',');
      const match = body.match(/\\pos\((-?\d+),(-?\d+)\)\}(.*)$/);
      result.chunks.push({
        start: assSeconds(fields[1]),
        end: assSeconds(fields[2]),
        x: match ? Number(match[1]) : 0,
        y: match ? Number(match[2]) : 0,
        text: match ? match[3] : body,
      });
    }
  }
  return result;
}

/** Draws the caption the export will burn at the playhead, in the area that contains it. */
function renderSubtitlePreview() {
  const mode = ui.subtitleMode.value;
  if (!state.media || mode !== 'burn') {
    subtitlePreview.hidden = true;
    return;
  }

  // Follow the playhead, not the active area: while playing, the caption must switch by itself as
  // the cursor crosses from one area into the next. `areaAt` prefers the active area on overlap.
  const index = areaAt(state.playhead);
  const target = index >= 0 ? state.areas[index] : null;
  const subtitles = target && target.subtitles;
  if (!subtitles || !subtitles.assText) {
    subtitlePreview.hidden = true;
    return;
  }

  if (!subtitles.parsed) subtitles.parsed = parseAss(subtitles.assText);
  const parsed = subtitles.parsed;
  if (!parsed.playResX || !parsed.playResY || parsed.chunks.length === 0) {
    subtitlePreview.hidden = true;
    return;
  }

  const relative = state.playhead - subtitles.start;
  const chunk = parsed.chunks.find((c) => relative >= c.start && relative <= c.end);
  if (!chunk) {
    subtitlePreview.hidden = true;
    return;
  }

  // The ASS coordinates are in output pixels; map them through the crop, then through the stage.
  const fit = fittedRect();
  const crop = target.crop;
  const left = fit.x + (crop.x + (chunk.x / parsed.playResX) * crop.w) * fit.scale;
  const top = fit.y + (crop.y + (chunk.y / parsed.playResY) * crop.h) * fit.scale;
  const fontSize = (parsed.fontSize / parsed.playResY) * crop.h * fit.scale;

  subtitlePreview.hidden = false;
  subtitlePreview.textContent = chunk.text;
  subtitlePreview.style.left = `${left}px`;
  subtitlePreview.style.top = `${top}px`;
  subtitlePreview.style.fontSize = `${Math.max(8, fontSize)}px`;
  subtitlePreview.style.maxWidth = `${Math.max(20, crop.w * fit.scale * 0.84)}px`;
}

// ------------------------------------------------------------------ project

/** Version of the sidecar JSON. Bump it when the shape changes in a way old files cannot feed. */
const PROJECT_VERSION = 1;

/** Everything worth restoring for one video: areas, crops, captions and the chosen audio. */
function projectData() {
  if (!state.media) return null;
  return {
    version: PROJECT_VERSION,
    app: 'ClipCrop',
    savedAt: new Date().toISOString(),
    source: {
      path: state.media.path,
      duration: state.media.duration,
      width: state.media.displayWidth,
      height: state.media.displayHeight,
    },
    active: state.active,
    primaryAudio: primaryAudioIndex(),
    subtitleMode: ui.subtitleMode.value,
    // Where the caption band sits; null means "the default for the aspect".
    captionY: state.captionY,
    // Overlay copy and the margin fill belong to the project too.
    overlay: state.overlay
      ? {
          enabled: state.overlay.enabled,
          source: { ...state.overlay.source },
          dest: { ...state.overlay.dest },
        }
      : null,
    background: state.background,
    areas: state.areas.map((area) => ({
      crop: { ...area.crop },
      trimIn: area.trimIn,
      trimOut: area.trimOut,
      // The paths are enough: the ASS body is read back on load, so the project never carries a
      // stale copy of the captions.
      subtitles: area.subtitles
        ? {
            srt: area.subtitles.srt,
            ass: area.subtitles.ass,
            start: area.subtitles.start,
            end: area.subtitles.end,
            language: area.subtitles.language,
            words: area.subtitles.words,
          }
        : null,
    })),
  };
}

/**
 * Writes the project now.
 *
 * Writes are chained: a slow one cannot land after a newer one and resurrect an old state.
 */
function saveProjectNow() {
  if (!state.media || !state.projectReady) return;
  const data = JSON.stringify(projectData());
  const source = state.media.path;
  state.projectWrite = state.projectWrite
    .then(() => invoke('save_project', { source, data }))
    .then((path) => {
      state.projectPath = path;
      state.projectSaveFailed = false;
    })
    .catch((err) => {
      logFrontend('error', `project save failed for ${source}: ${err}`);
      if (!state.projectSaveFailed) {
        state.projectSaveFailed = true;
        setStatus(`Projeto não salvo ao lado do vídeo: ${err}`, true);
      }
    });
}

/** True when the saved project belongs to this exact video, not to an older encode. */
function projectMatches(project, media) {
  if (!project || project.version !== PROJECT_VERSION) return false;
  const source = project.source || {};
  if (source.width !== media.displayWidth || source.height !== media.displayHeight) return false;
  if (Math.abs((source.duration || 0) - media.duration) > 0.5) return false;
  return Array.isArray(project.areas) && project.areas.length > 0;
}

/** Rebuilds the areas from a project, re-reading each ASS so the caption preview still works. */
async function applyProject(project, media) {
  const frame = { w: media.displayWidth, h: media.displayHeight };
  const areas = [];

  for (const raw of project.areas) {
    const crop = clampCanvasCrop(raw.crop || defaultCrop(frame), frame);
    const trimIn = clampTime(Number(raw.trimIn) || 0);
    const trimOut = Math.max(trimIn + 0.05, clampTime(Number(raw.trimOut) || media.duration));
    let subtitles = null;

    if (raw.subtitles && raw.subtitles.ass) {
      try {
        const assText = await invoke('read_text', { path: raw.subtitles.ass });
        subtitles = { ...raw.subtitles, assText };
      } catch (err) {
        // The caption file may have been moved or deleted; the areas are still worth restoring.
        logFrontend('warn', `project: caption missing ${raw.subtitles.ass}: ${err}`);
      }
    }

    areas.push({ id: areas.length + 1, crop, trimIn, trimOut, subtitles });
  }

  state.areas = areas;
  state.active = Math.min(Math.max(Number(project.active) || 0, 0), areas.length - 1);
  state.nextAreaId = areas.length + 1;
  state.playhead = state.trimIn;

  if (project.primaryAudio !== null && project.primaryAudio !== undefined) {
    const wanted = String(project.primaryAudio);
    if (Array.from(ui.primaryAudio.options).some((option) => option.value === wanted)) {
      ui.primaryAudio.value = wanted;
    }
  }
  if (project.subtitleMode) ui.subtitleMode.value = project.subtitleMode;
  // A saved anchor only means something when it is a real fraction.
  state.captionY = Number.isFinite(Number(project.captionY)) && project.captionY !== null
    ? Math.min(Math.max(Number(project.captionY), 0.05), 0.95)
    : null;
  state.background = project.background === 'blur' ? 'blur' : 'black';
  const activeCrop = state.areas[state.active].crop;
  state.overlay = sanitizeOverlay(project.overlay, frame, activeCrop)
    || state.overlay
    || defaultOverlay();
}

/** Loads the sidecar project for `media`, if it exists and still describes this file. */
async function restoreProject(media) {
  try {
    const text = await invoke('load_project', { source: media.path });
    if (!text) return false;
    const project = JSON.parse(text);
    if (!projectMatches(project, media)) {
      logFrontend('warn', `project ignored for ${media.path}: version or media mismatch`);
      return false;
    }
    await applyProject(project, media);
    logFrontend('info', `project restored for ${media.path}: ${state.areas.length} area(s)`);
    return true;
  } catch (err) {
    logFrontend('warn', `project load failed for ${media.path}: ${err}`);
    return false;
  }
}

// ------------------------------------------------------------------ open

/** Last path segment, which is all of a long path that fits under the spinner. */
function baseName(path) {
  return String(path).split(/[\\/]/).pop();
}

function setOpeningPhase(text) {
  ui.openingPhase.textContent = text;
}

/** Switches the bar between a sliding fill and a real fraction. */
function openingDeterminate(on) {
  ui.openingFill.classList.toggle('indeterminate', !on);
  if (!on) ui.openingFill.style.width = '';
}

/** Shown from the click until the first frame decodes; also covers `--uitest` opens. */
function showOpening(path) {
  ui.opening.hidden = false;
  ui.hint.hidden = true;
  ui.openingName.textContent = baseName(path);
  ui.openingName.title = String(path);
  setOpeningPhase('Lendo o vídeo…');
  openingDeterminate(false);
}

/**
 * The player's `buffered` range is the only honest progress available before the first frame:
 * ffprobe and the remux report nothing while they run, so those phases keep the sliding fill.
 */
function updateOpeningProgress() {
  if (ui.opening.hidden) return;
  const duration = video.duration;
  if (!Number.isFinite(duration) || duration <= 0 || video.buffered.length === 0) return;
  const end = video.buffered.end(video.buffered.length - 1);
  const percent = Math.min(100, Math.max(0, (end / duration) * 100));
  openingDeterminate(true);
  ui.openingFill.style.width = `${percent.toFixed(1)}%`;
}

function hideOpening() {
  ui.opening.hidden = true;
  openingDeterminate(false);
}

async function openPath(path) {
  if (!path) return;
  stopPlayback();
  setStatus('Lendo o vídeo…');
  showOpening(path);
  const started = performance.now();
  const mark = (label) => logFrontend('info', `open: ${label} ${Math.round(performance.now() - started)}ms`);

  // MKV/AVI/TS cannot be streamed by WebView2: remux to a cached faststart MP4 first. MP4/MOV/WebM
  // come back untouched, so this costs one command round-trip.
  let previewPath = path;
  const ext = path.split('.').pop().toLowerCase();
  if (['mkv', 'avi', 'ts'].includes(ext)) {
    setStatus('Preparando prévia…');
    setOpeningPhase('Preparando a prévia…');
  }
  try {
    const prepared = await invoke('prepare_preview', { path });
    previewPath = prepared.path;
    if (prepared.remuxed) mark('preview remux');
    if (prepared.detail) logFrontend('warn', `preview remux: ${prepared.detail}`);
  } catch (err) {
    logFrontend('warn', `prepare_preview failed: ${err}`);
  }

  // Start the fetch before ffprobe: the webview reads the header while Rust reads the metadata, so
  // the first frame does not wait for the probe. On a large file this is the difference between a
  // blank stage and a picture.
  setPreviewSource(tauri.core.convertFileSrc(previewPath));
  mark('src set');
  setOpeningPhase('Abrindo o primeiro frame…');
  setStatus('Abrindo o primeiro frame…');

  // If the first frame takes a while, ffmpeg grabs a still so the stage is not blank.
  clearTimeout(state.posterTimer);
  video.poster = '';
  state.posterTimer = setTimeout(async () => {
    if (video.readyState >= 2) return;
    try {
      const still = await invoke('poster', { path, seconds: 0 });
      if (video.readyState < 2) {
        video.poster = tauri.core.convertFileSrc(still);
        mark('poster');
        setOpeningPhase('Lendo o primeiro frame…');
      }
    } catch (err) {
      logFrontend('warn', `poster failed: ${err}`);
    }
  }, 700);

  try {
    const media = await invoke('probe', { path });
    mark('probe done');
    state.media = media;
    state.projectReady = false;
    state.projectSaveFailed = false;
    // One area to start with, already in the shape short-form video wants.
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: 0,
      trimOut: media.duration,
      subtitles: null,
    }];
    state.active = 0;
    state.nextAreaId = 2;
    state.playhead = 0;
    state.autoPlay = true;
    // A new clip always opens at full width: a zoom belongs to the clip it was made on.
    state.view = { start: 0, end: 0 };
    rulerKey = '';
    // The caption anchor belongs to the project, not to the app.
    state.captionY = null;
    state.background = 'black';
    state.overlay = defaultOverlay();
    state.fitOverride = null;
    resetHistory();
    populateAudio(media);
    ui.subtitleMode.value = 'none';

    // A project beside the video wins over the default area.
    const restored = await restoreProject(media);
    mark('project');

    document.title = `ClipCrop — ${path.split(/[\\/]/).pop()}`;
    showMediaSummary(media);
    setStatus(`${media.displayWidth}×${media.displayHeight} · ${media.fps.toFixed(3)} fps · ${formatTime(media.duration)} · ${media.videoCodec}${restored ? ' · projeto restaurado' : ''}`);
    renderAll();
    state.projectReady = true;

    // Start playing as soon as the metadata is there. Silent autoplay would look broken, so a
    // refused gesture leaves it paused with a hint instead of muting.
    await waitForMetadata();
    mark('metadata');
    if (video.readyState >= 2) {
      clearTimeout(state.posterTimer);
      video.poster = '';
      mark('first frame');
      hideOpening();
    } else {
      video.addEventListener('loadeddata', () => {
        clearTimeout(state.posterTimer);
        video.poster = '';
        mark('first frame');
        hideOpening();
      }, { once: true });
    }
    await startPlayback(state.trimIn, false);
  } catch (err) {
    video.removeAttribute('src');
    video.load();
    hideOpening();
    setStatus(`Não foi possível abrir: ${err}`, true);
    logFrontend('error', `open failed for ${path}: ${err}`);
    console.error(err);
  }
}

/** Fills the read-only media chip: dimensions, rate and full length. */
function showMediaSummary(media) {
  ui.mediaLabel.textContent =
    `${media.displayWidth}×${media.displayHeight} · ${media.fps.toFixed(2)} fps · ${formatTime(media.duration)}`;
}

/** Fills the primary-audio selector; hidden when the clip has a single track. */
function populateAudio(media) {
  const streams = media.audioStreams || [];
  ui.primaryAudio.innerHTML = '';
  streams.forEach((stream, index) => {
    const option = document.createElement('option');
    option.value = String(stream.index);
    const name = stream.title || stream.language || `faixa ${index + 1}`;
    option.textContent = `${index + 1} · ${name} (${stream.codec}, ${stream.channels}ch)`;
    ui.primaryAudio.appendChild(option);
  });
  if (streams.length) ui.primaryAudio.value = String(streams[0].index);
  ui.audioWrap.hidden = streams.length < 2;
}

/** Source index of the track the user picked, or null for "keep the source order". */
function primaryAudioIndex() {
  const value = ui.primaryAudio.value;
  return value === '' ? null : Number(value);
}

/**
 * Swaps the preview to the chosen primary track.
 *
 * A <video> element always plays the default track of its container, so the only way to hear the
 * chosen one is to remux it first. Rust copies the video stream and returns a temp file; the
 * original stays untouched and is still what the export reads.
 */
async function switchPreviewAudio() {
  if (!state.media || state.busy) return;
  const primary = primaryAudioIndex();
  if (primary === null) return;

  const time = video.currentTime;
  const wasPlaying = state.playing;

  try {
    const result = await invoke('preview_audio', {
      path: state.media.path,
      primaryAudio: primary,
    });

    if (!result.remuxed) {
      if (result.detail) setStatus(`Prévia no áudio original: ${result.detail}`, true);
      else setStatus('Essa faixa já toca como padrão.');
      return;
    }

    stopPlayback();
    setPreviewSource(tauri.core.convertFileSrc(result.path));
    await waitForMetadata();
    video.currentTime = Math.min(time, video.duration || time);
    state.playhead = video.currentTime;
    renderTimeline();
    if (wasPlaying) await startPlayback(video.currentTime, false);
    setStatus(`Prévia tocando a faixa ${primary + 1} como primária.`);
  } catch (err) {
    setStatus(`Prévia de áudio: ${err}`, true);
  }
}

/** Resolves once the video element has metadata, or after a short timeout. */
function waitForMetadata() {
  return new Promise((resolve) => {
    if (video.readyState >= 1) {
      resolve();
      return;
    }
    const timer = setTimeout(resolve, 5000);
    video.addEventListener('loadedmetadata', () => { clearTimeout(timer); resolve(); }, { once: true });
    video.addEventListener('error', () => { clearTimeout(timer); resolve(); }, { once: true });
  });
}

function openDialog() {
  // The webview cannot show a native dialog by itself; Rust side would need a plugin.
  // Tauri's file dialog plugin is optional, so the input is used as a fallback.
  const input = document.createElement('input');
  input.type = 'file';
  input.accept = 'video/*,.mkv,.ts,.m4v';
  input.onchange = () => {
    const file = input.files && input.files[0];
    if (!file) return;
    const path = file.path || file.name;
    openPath(path);
  };
  input.click();
}

// ------------------------------------------------------------------ seeking

function seekTo(seconds, force = false) {
  const t = clampTime(snapToFrame(seconds));
  state.playhead = t;
  if (!force && Math.abs(video.currentTime - t) < 1e-4) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      video.removeEventListener('seeked', done);
      resolve();
    };
    video.addEventListener('seeked', done);
    video.currentTime = t;
    // Guard against a missing 'seeked' event (same timestamp).
    setTimeout(done, 400);
  });
}

/** Throttled seek while scrubbing: one pending seek at a time, playhead moves immediately. */
function requestSeek(seconds) {
  const t = clampTime(snapToFrame(seconds));
  state.playhead = t;
  state.lastSeek = t;
  renderTimeline();
  if (state.seekTimer) return;
  state.seekTimer = setTimeout(async () => {
    state.seekTimer = 0;
    await seekTo(state.lastSeek);
    renderTimeline();
  }, 30);
}

/** Drops a seek that has not run yet, so it cannot fight playback. */
function cancelPendingSeek() {
  if (state.seekTimer) {
    clearTimeout(state.seekTimer);
    state.seekTimer = 0;
  }
}

/* Volume: the element is unmuted by default; the slider and the mute button drive it. */
function updateVolumeUi() {
  const silent = video.muted || video.volume === 0;
  ui.mute.textContent = silent ? '🔇' : '🔊';
  ui.mute.classList.toggle('active', silent);
  if (document.activeElement !== ui.volume) {
    ui.volume.value = video.muted ? 0 : video.volume;
  }
}

function toggleMute() {
  video.muted = !video.muted;
  if (!video.muted && video.volume === 0) video.volume = 1;
  updateVolumeUi();
}

// ------------------------------------------------------------------ playback

/**
 * Starts playback from `from` and loops at the selection end.
 *
 * `mutedFallback` is for actions the user just triggered: if the browser refuses audible playback
 * the picture still moves. Automatic playback passes false, because silent autoplay looks broken.
 */
async function startPlayback(from, mutedFallback = true, playTo = null) {
  if (!state.media) return;
  if (state.trimOut - state.trimIn < 0.05) {
    setStatus('Seleção curta demais para tocar.', true);
    return;
  }

  state.autoPlay = true;
  // `playTo` set means free playback: stop at that second instead of looping inside the area.
  state.playTo = playTo;
  const token = ++state.playToken;

  // Jump and play without awaiting anything in between: the browser only allows audible playback
  // while the user gesture is still fresh.
  cancelPendingSeek();
  const start = clampTime(from);
  state.playhead = start;
  video.currentTime = start;
  state.playing = true;
  syncBlurVideo(true);
  renderAll();
  setStatus('Tocando seleção…');

  try {
    await video.play();
  } catch (err) {
    // A newer start/stop owns the state now: an old play() rejection must not clobber it.
    if (token !== state.playToken) return;
    if (err && err.name === 'NotAllowedError' && mutedFallback) {
      video.muted = true;
      updateVolumeUi();
      try {
        await video.play();
        setStatus('Sem permissão para áudio: tocando mudo. Clique no alto-falante.', true);
      } catch (again) {
        state.playing = false;
        renderAll();
        setStatus(`Não foi possível tocar: ${again}`, true);
        return;
      }
    } else if (err && err.name === 'NotAllowedError') {
      state.playing = false;
      renderAll();
      setStatus('Pressione Espaço para tocar.');
      return;
    } else {
      state.playing = false;
      renderAll();
      logFrontend('error', `playback failed at ${start.toFixed(3)}s: ${err && err.name}: ${err}`);
      setStatus(`Não foi possível tocar: ${err}`, true);
      return;
    }
  }
  tickPlayback(token);
}

async function togglePlayback() {
  if (!state.media) return;
  if (state.playing) {
    // This is the one action that means "stop": nothing resumes it automatically.
    state.autoPlay = false;
    stopPlayback();
    return;
  }
  await startPlayback(state.trimIn);
}

function tickPlayback(token = state.playToken) {
  if (!state.playing || token !== state.playToken) return;
  followPlayhead();
  renderTimeline();
  syncBlurVideo();
  drawOverlayPreview();
  // Free playback (a middle click outside every area) runs to the end of the file and stops;
  // inside an area the picture loops until the user says so.
  if (state.playTo !== null) {
    if (video.currentTime >= state.playTo - 1e-3) {
      stopPlayback();
      return;
    }
  } else if (video.currentTime >= state.trimOut - 1e-3) {
    // Loop inside the area: the picture only stops when the user says so.
    video.currentTime = state.trimIn;
    state.playhead = state.trimIn;
    syncBlurVideo(true);
    renderTimeline();
  }
  requestAnimationFrame(() => tickPlayback(token));
}

/** Resumes from the active area's start when the user has not pressed stop. */
function resumeIfAutoPlay() {
  if (!state.autoPlay || !state.media || state.busy) return;
  startPlayback(state.trimIn, false);
}

function stopPlayback() {
  // Invalidate any pending play() and the current rAF loop.
  state.playToken += 1;
  state.playTo = null;
  if (!state.playing) return;
  state.playing = false;
  video.pause();
  if (!videoBlur.paused) videoBlur.pause();
  renderAll();
}

// ------------------------------------------------------------------ crop dragging

/** Pointer position in display (video) pixels. */
function stagePoint(clientX, clientY) {
  const fit = fittedRect();
  const rect = stage.getBoundingClientRect();
  const scale = fit.scale || 1;
  return {
    x: (clientX - rect.left - fit.x) / scale,
    y: (clientY - rect.top - fit.y) / scale,
    scale,
  };
}

function onCropPointerDown(event) {
  if (!state.media || event.button !== 0) return;
  const handle = event.target.dataset ? event.target.dataset.h : null;
  const rect = stage.getBoundingClientRect();
  const localX = event.clientX - rect.left;
  const localY = event.clientY - rect.top;

  beginEdit();
  const frozen = fittedRect();
  state.fitOverride = frozen;
  state.drag = {
    kind: 'crop',
    handle: handle || 'move',
    startCrop: { ...state.crop },
    originX: localX,
    originY: localY,
    scale: frozen.scale || 1,
  };
  try { cropbox.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
  event.preventDefault();
  event.stopPropagation();
}

/**
 * Applies one crop drag step.
 *
 * The default is a Photoshop-style centre resize; holding Alt anchors the opposite edge instead.
 * Shift locks the ratio the drag started with.
 */
function updateCropDrag(clientX, clientY, shift, alt) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'crop' || !state.media) return;

  const rect = stage.getBoundingClientRect();
  const localX = clientX - rect.left;
  const localY = clientY - rect.top;
  const dx = Math.round((localX - drag.originX) / drag.scale);
  const dy = Math.round((localY - drag.originY) / drag.scale);
  const frame = { w: state.media.displayWidth, h: state.media.displayHeight };

  if (drag.handle === 'move') {
    const moved = moveCrop(drag.startCrop, frame, dx, dy, true);
    state.guide = null;
    renderGuides();
    if (moved.x !== state.crop.x || moved.y !== state.crop.y) {
      state.crop = moved;
      renderCrop();
      renderFields();
    }
    return;
  }

  const centre = !alt;
  const aspect = shift && drag.startCrop.h > 0
    ? drag.startCrop.w / drag.startCrop.h
    : null;

  const next = resizeCrop(drag.startCrop, frame, drag.handle, dx, dy, aspect, centre, true);

  // Snap to the nearest offered ratio, unless a ratio is already locked by Shift.
  let snapped = next;
  let active = null;
  if (!shift) {
    const rawAspect = next.w / next.h;
    let best = null;
    for (const ratio of RATIOS) {
      const delta = Math.abs(rawAspect - ratio.value) / ratio.value;
      if (delta <= SNAP_TOLERANCE && (!best || delta < best.delta)) best = { ratio, delta };
    }
    if (best) {
      snapped = centre
        ? withAspectCentered(next, frame, best.ratio.value, true)
        : withAspect(next, frame, best.ratio.value, drag.handle, true);
      active = best.ratio.name;
    }
  }

  state.guide = { rect: next, handle: drag.handle, centre, active, outside: true };
  renderGuides();

  if (snapped.x !== state.crop.x || snapped.y !== state.crop.y
    || snapped.w !== state.crop.w || snapped.h !== state.crop.h) {
    state.crop = snapped;
    renderCrop();
    renderFields();
  }
}

function onCropPointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'crop') return;
  state.lastCropPointer = { x: event.clientX, y: event.clientY };
  updateCropDrag(event.clientX, event.clientY, event.shiftKey, event.altKey);
}

function onCropPointerUp(event) {
  if (state.drag && state.drag.kind === 'crop') {
    state.drag = null;
    state.guide = null;
    state.lastCropPointer = null;
    state.fitOverride = null;
    renderGuides();
    renderCrop();
    endEdit();
    try { cropbox.releasePointerCapture(event.pointerId); } catch { /* already released */ }
  }
}

// ------------------------------------------------------------------ overlay dragging

/** Moves an overlay rect, keeping it inside its bounds. */
function moveOverlayRect(start, dx, dy, bounds) {
  return clampCrop(
    { x: start.x + dx, y: start.y + dy, w: start.w, h: start.h },
    { w: bounds.w, h: bounds.h },
  );
}

/** Resizes an overlay rect from any handle; the opposite edge stays put and the aspect is free. */
function resizeOverlayRect(start, handle, dx, dy, bounds) {
  let left = start.x, top = start.y;
  let right = start.x + start.w, bottom = start.y + start.h;

  if (handle.includes('w')) left += dx;
  if (handle.includes('e')) right += dx;
  if (handle.includes('n')) top += dy;
  if (handle.includes('s')) bottom += dy;

  if (right - left < MIN_CROP) {
    if (handle.includes('w')) left = right - MIN_CROP;
    else right = left + MIN_CROP;
  }
  if (bottom - top < MIN_CROP) {
    if (handle.includes('n')) top = bottom - MIN_CROP;
    else bottom = top + MIN_CROP;
  }

  return clampCrop(
    { x: left, y: top, w: right - left, h: bottom - top },
    { w: bounds.w, h: bounds.h },
  );
}

function overlayBounds(part) {
  if (part === 'source') {
    return { w: state.media.displayWidth, h: state.media.displayHeight };
  }
  return { w: Math.max(MIN_CROP, state.crop.w), h: Math.max(MIN_CROP, state.crop.h) };
}

function onOverlayPointerDown(event) {
  const overlay = state.overlay;
  if (!state.media || !overlay || !overlay.enabled || event.button !== 0) return;
  const part = event.currentTarget.dataset.part;
  if (part !== 'source' && part !== 'dest') return;

  const handle = event.target.dataset ? event.target.dataset.h : null;
  const start = { ...(part === 'source' ? overlay.source : overlay.dest) };
  const frozen = fittedRect();
  beginEdit();
  state.fitOverride = frozen;
  state.drag = {
    kind: 'overlay',
    part,
    handle: handle || 'move',
    start,
    originX: event.clientX,
    originY: event.clientY,
    scale: frozen.scale || 1,
  };
  try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
  event.preventDefault();
  event.stopPropagation();
}

function onOverlayPointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'overlay' || !state.overlay) return;
  event.stopPropagation();
  const dx = Math.round((event.clientX - drag.originX) / drag.scale);
  const dy = Math.round((event.clientY - drag.originY) / drag.scale);
  const bounds = overlayBounds(drag.part);
  const next = drag.handle === 'move'
    ? moveOverlayRect(drag.start, dx, dy, bounds)
    : resizeOverlayRect(drag.start, drag.handle, dx, dy, bounds);

  if (drag.part === 'source') state.overlay.source = next;
  else state.overlay.dest = next;
  renderCrop();
}

function onOverlayPointerUp(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'overlay') return;
  state.drag = null;
  state.fitOverride = null;
  try { event.currentTarget.releasePointerCapture(event.pointerId); } catch { /* released */ }
  renderCrop();
  endEdit();
}

// ------------------------------------------------------------------ drawing a new area

/** Shift+drag on the picture draws another area, with the active area's time range. */
function onStagePointerDown(event) {
  if (!state.media || event.button !== 0 || !event.shiftKey) return;
  const point = stagePoint(event.clientX, event.clientY);
  state.drag = {
    kind: 'areaDraw',
    origin: point,
    rect: { x: point.x, y: point.y, w: 0, h: 0 },
  };
  try { stage.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
  event.preventDefault();
}

function onStagePointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'areaDraw') return;
  const point = stagePoint(event.clientX, event.clientY);
  drag.rect = {
    x: Math.min(drag.origin.x, point.x),
    y: Math.min(drag.origin.y, point.y),
    w: Math.abs(point.x - drag.origin.x),
    h: Math.abs(point.y - drag.origin.y),
  };
  renderNewArea();
}

function renderNewArea() {
  const drag = state.drag;
  if (!drag || drag.kind !== 'areaDraw') {
    newAreaBox.hidden = true;
    return;
  }
  const fit = fittedRect();
  newAreaBox.hidden = false;
  newAreaBox.style.left = `${fit.x + drag.rect.x * fit.scale}px`;
  newAreaBox.style.top = `${fit.y + drag.rect.y * fit.scale}px`;
  newAreaBox.style.width = `${Math.max(1, drag.rect.w * fit.scale)}px`;
  newAreaBox.style.height = `${Math.max(1, drag.rect.h * fit.scale)}px`;
}

function onStagePointerUp(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'areaDraw') return;

  state.drag = null;
  newAreaBox.hidden = true;
  try { stage.releasePointerCapture(event.pointerId); } catch { /* already released */ }

  if (drag.rect.w < MIN_CROP || drag.rect.h < MIN_CROP) {
    setStatus('Arraste mais para criar uma área (mínimo 16 px).', true);
    renderAll();
    return;
  }

  const frame = { w: state.media.displayWidth, h: state.media.displayHeight };
  addArea(clampCrop(drag.rect, frame));
}

/** Clicking a ghost activates it; Ctrl+click deletes it. */
function onGhostPointerDown(event) {
  const node = event.target.closest ? event.target.closest('.ghost') : null;
  if (!node) return;
  const index = Number(node.dataset.index);
  if (!Number.isInteger(index)) return;

  event.preventDefault();
  event.stopPropagation();

  if (event.ctrlKey || event.metaKey) {
    deleteArea(index);
    return;
  }
  activateArea(index);
}

// ------------------------------------------------------------------ timeline dragging

function timelineTimeAt(clientX) {
  const rect = track.getBoundingClientRect();
  const width = rect.width || 1;
  const fraction = Math.min(Math.max((clientX - rect.left) / width, 0), 1);
  return viewStart() + viewSpan() * fraction;
}

/** Sets the in or out point and drags the playhead along, so the cut frame is always visible. */
function applyTrim(kind, seconds) {
  const t = snapToFrame(seconds);
  if (kind === 'trimIn') {
    state.trimIn = Math.min(Math.max(t, 0), state.trimOut);
    requestSeek(state.trimIn);
  } else {
    state.trimOut = Math.max(Math.min(t, duration()), state.trimIn);
    requestSeek(state.trimOut);
  }
  renderTimeline();
  renderFields();
}

/** Moves an area along the timeline, keeping its length exactly. */
function moveAreaTo(drag, t) {
  const target = state.areas[drag.index];
  if (!target) return;
  const length = drag.startOut - drag.startIn;
  const total = duration();
  // The grab point stays under the cursor, and the area cannot leave the video.
  const wanted = drag.startIn + (t - drag.grabTime);
  const from = Math.min(Math.max(wanted, 0), Math.max(0, total - length));
  target.trimIn = snapToFrame(from);
  target.trimOut = target.trimIn + length;
  renderTimeline();
  renderFields();
}

/** Index of the area that contains `t`, preferring the active one when ranges overlap. */
function areaAt(t) {
  const current = state.areas[state.active];
  if (current && t >= current.trimIn && t <= current.trimOut) return state.active;
  return state.areas.findIndex((a) => t >= a.trimIn && t <= a.trimOut);
}

/** Index of the area whose time range is closest to `t`. */
function nearestArea(t) {
  let best = -1;
  let bestDistance = Infinity;
  state.areas.forEach((a, index) => {
    const distance = t < a.trimIn ? a.trimIn - t : t > a.trimOut ? t - a.trimOut : 0;
    if (distance < bestDistance) {
      bestDistance = distance;
      best = index;
    }
  });
  return best;
}

function onTimelinePointerDown(event) {
  if (!state.media) return;
  stopPlayback();
  event.preventDefault();

  const rect = track.getBoundingClientRect();
  const width = rect.width || 1;
  const pxPerSecond = viewSpan() > 0 ? width / viewSpan() : 0;
  const t = snapToFrame(timelineTimeAt(event.clientX));

  const inX = rect.left + (state.trimIn - viewStart()) * pxPerSecond;
  const outX = rect.left + (state.trimOut - viewStart()) * pxPerSecond;
  const dIn = Math.abs(event.clientX - inX);
  const dOut = Math.abs(event.clientX - outX);

  // 1. A marker of the active area always wins, whichever button grabbed it.
  if (event.button !== 1 && (dIn <= 8 || dOut <= 8)) {
    const kind = dIn <= dOut ? 'trimIn' : 'trimOut';
    state.drag = { kind, autoPlay: true };
    try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
    beginEdit();
    applyTrim(kind, t);
    return;
  }

  // 2. Ctrl+click on an area deletes it.
  if (event.ctrlKey || event.metaKey) {
    const hit = areaAt(t);
    if (hit >= 0) {
      deleteArea(hit);
      return;
    }
  }

  // 3. Shift+drag inside an area moves it in time; outside every area it creates a new one.
  if (event.button === 0 && event.shiftKey) {
    const hit = areaAt(t);
    if (hit >= 0) {
      activateArea(hit, false);
      const target = state.areas[hit];
      state.drag = {
        kind: 'areaMove',
        index: hit,
        grabTime: t,
        startIn: target.trimIn,
        startOut: target.trimOut,
      };
      try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
      beginEdit();
      renderTimeline();
      return;
    }
    state.drag = { kind: 'areaDrag', startTime: t, endTime: t };
    try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
    renderTimeline();
    return;
  }

  // 4. Middle click only moves the playhead, and plays from there on release. Inside an area the
  //    loop stays inside it; outside every area it plays freely from the click to the end of the
  //    file, because there is no area to loop into.
  if (event.button === 1) {
    const hit = areaAt(t);
    if (hit >= 0) {
      activateArea(hit, false);
      state.drag = { kind: 'scrub', autoPlay: true, playTo: null };
    } else {
      state.drag = { kind: 'scrub', autoPlay: true, playTo: duration() };
    }
    try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
    requestSeek(t);
    return;
  }

  // 5. Inside an area: left sets its start, right sets its end — of that area, not the active one.
  const hit = areaAt(t);
  if (hit >= 0) {
    activateArea(hit, false);
    const kind = event.button === 2 ? 'trimOut' : 'trimIn';
    state.drag = { kind, autoPlay: true };
    try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
    beginEdit();
    applyTrim(kind, t);
    return;
  }

  // 6. Outside every area: the nearest one grows to include the click.
  const nearest = nearestArea(t);
  if (nearest < 0) return;
  activateArea(nearest, false);
  const target = state.areas[nearest];
  const kind = t < target.trimIn ? 'trimIn' : 'trimOut';
  state.drag = { kind, autoPlay: false };
  try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
  beginEdit();
  applyTrim(kind, t);
}

function onTimelinePointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind === 'crop' || drag.kind === 'areaDraw' || drag.kind === 'viewPan') return;
  const t = snapToFrame(timelineTimeAt(event.clientX));

  if (drag.kind === 'areaMove') {
    moveAreaTo(drag, t);
    return;
  }
  if (drag.kind === 'areaDrag') {
    drag.endTime = t;
    renderTimeline();
    return;
  }
  if (drag.kind === 'scrub') requestSeek(t);
  else applyTrim(drag.kind, t);
}

function onTimelinePointerUp(event) {
  const drag = state.drag;
  if (!drag || drag.kind === 'crop' || drag.kind === 'areaDraw' || drag.kind === 'viewPan') return;

  state.drag = null;
  try { timeline.releasePointerCapture(event.pointerId); } catch { /* already released */ }

  if (drag.kind === 'areaDrag') {
    const from = Math.min(drag.startTime, drag.endTime);
    const to = Math.max(drag.startTime, drag.endTime);
    if (to - from < 0.1) {
      setStatus('Arraste mais para criar uma área.', true);
      renderAll();
      return;
    }
    withHistory(() => {
      const source = area();
      state.areas.push({
        id: state.nextAreaId++,
        crop: { ...source.crop },
        trimIn: from,
        trimOut: to,
        subtitles: null,
      });
      state.active = state.areas.length - 1;
    });
    renderAll();
    setStatus(`Área ${state.areas.length} criada · ${formatTime(to - from)}.`);
    return;
  }

  if (drag.kind === 'areaMove') {
    endEdit();
    renderAll();
    const moved = state.areas[drag.index];
    setStatus(
      `Área ${drag.index + 1} movida para ${formatTime(moved.trimIn)}–${formatTime(moved.trimOut)}.`,
    );
    return;
  }

  endEdit();
  renderFields();

  // Releasing a marker plays what it just marked: from the new start, or the last couple of
  // seconds before the new end, so the cut frame is seen and heard. A middle-drag leaves the
  // area alone, so it plays from wherever the cursor was dropped.
  if (drag.autoPlay && drag.kind === 'trimIn') {
    startPlayback(state.trimIn);
  } else if (drag.autoPlay && drag.kind === 'trimOut') {
    startPlayback(Math.max(state.trimIn, state.trimOut - 2));
  } else if (drag.autoPlay && drag.kind === 'scrub') {
    startPlayback(state.playhead, true, drag.playTo ?? null);
  } else {
    renderAll();
  }
}

// ------------------------------------------------------------------ timeline zoom

/** Wheel over the timeline zooms around the pointer; Shift+wheel pans the window. */
function onTimelineWheel(event) {
  if (!state.media) return;
  event.preventDefault();

  const rect = track.getBoundingClientRect();
  const width = trackWidth();
  const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
  const span = viewSpan();

  if (event.shiftKey) {
    // Pan: the wheel moves the window and the zoom stays exactly as it is.
    setView(viewStart() + (delta / width) * span * 2, span);
    return;
  }

  // Zoom: the time under the pointer must stay under the pointer.
  const anchorPx = Math.min(Math.max(event.clientX - rect.left, 0), width);
  const anchorTime = pxToTime(anchorPx);
  const factor = Math.exp(delta * 0.0018);
  const next = Math.min(Math.max(span * factor, MIN_VIEW_SPAN), duration());
  setView(anchorTime - (anchorPx / width) * next, next);
}

/** Dragging the ruler pans the window, so a zoomed timeline can be walked without the wheel. */
function onRulerPointerDown(event) {
  if (!state.media) return;
  event.preventDefault();
  event.stopPropagation();
  state.drag = { kind: 'viewPan', startX: event.clientX, startView: viewStart() };
  try { ruler.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }
}

function onRulerPointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind !== 'viewPan') return;
  event.stopPropagation();
  const width = trackWidth();
  const dx = event.clientX - drag.startX;
  setView(drag.startView - (dx / width) * viewSpan(), viewSpan());
}

function onRulerPointerUp(event) {
  if (!state.drag || state.drag.kind !== 'viewPan') return;
  event.stopPropagation();
  state.drag = null;
  try { ruler.releasePointerCapture(event.pointerId); } catch { /* already released */ }
}

/** Keeps the playhead inside the window while playing, so a zoomed view follows the cut. */
function followPlayhead() {
  if (!state.playing || state.view.end === 0) return;
  const span = viewSpan();
  const start = viewStart();
  const margin = span * 0.15;
  if (state.playhead > start + span - margin || state.playhead < start) {
    setView(state.playhead - margin, span);
  }
}

// ------------------------------------------------------------------ actions

/** Areas in output order: earliest first, so the joined clip reads like the source. */
function orderedAreas() {
  return [...state.areas].sort((a, b) => a.trimIn - b.trimIn || a.id - b.id);
}

/** Size every area is fitted to: the first one in output order. */
function globalOutputSize() {
  return outputSize(orderedAreas()[0].crop);
}

/**
 * Makes another area active. `play` is false while a timeline drag is starting, so the click that
 * selects an area does not fight the drag; the release starts playback instead.
 */
function activateArea(index, play = true) {
  if (index < 0 || index >= state.areas.length || index === state.active) return;
  stopPlayback();
  state.active = index;
  renderAll();
  saveProjectNow();
  if (play) resumeIfAutoPlay();
}

function addArea(crop) {
  const source = area();
  withHistory(() => {
    state.areas.push({
      id: state.nextAreaId++,
      crop: { ...crop },
      trimIn: source.trimIn,
      trimOut: source.trimOut,
      subtitles: null,
    });
    state.active = state.areas.length - 1;
  });
  renderAll();
  setStatus(`Área ${state.areas.length} criada · ${crop.w}×${crop.h}.`);
}

function deleteArea(index) {
  if (state.areas.length <= 1) {
    setStatus('Precisa sobrar pelo menos uma área.', true);
    return;
  }
  withHistory(() => {
    state.areas.splice(index, 1);
    if (state.active >= state.areas.length) state.active = state.areas.length - 1;
    else if (state.active > index) state.active -= 1;
  });
  renderAll();
  setStatus(`Área removida · ${state.areas.length} restantes.`);
}

function cycleArea(delta) {
  if (state.areas.length < 2) return;
  const next = (state.active + delta + state.areas.length) % state.areas.length;
  activateArea(next);
}

/** N: another area with the same crop, starting where the active one ends. */
function newAreaAfterActive() {
  if (!state.media) return;
  const source = area();
  const length = Math.max(0.1, source.trimOut - source.trimIn);
  const start = Math.min(source.trimOut, Math.max(0, duration() - 0.1));
  const end = Math.min(duration(), start + length);

  if (end - start < 0.1) {
    setStatus('Não há espaço depois desta área.', true);
    return;
  }

  withHistory(() => {
    state.areas.push({
      id: state.nextAreaId++,
      crop: { ...source.crop },
      trimIn: start,
      trimOut: end,
      subtitles: null,
    });
    state.active = state.areas.length - 1;
  });
  renderAll();
  setStatus(`Área ${state.areas.length} criada em ${formatTime(start)}.`);
}

function setIn() {
  if (!state.media) return;
  withHistory(() => {
    state.trimIn = Math.min(state.playhead, state.trimOut);
  });
  renderTimeline();
  renderFields();
}

function setOut() {
  if (!state.media) return;
  withHistory(() => {
    state.trimOut = Math.max(state.playhead, state.trimIn);
  });
  renderTimeline();
  renderFields();
}

function step(frames, seconds) {
  if (!state.media) return;
  stopPlayback();
  const base = state.playhead;
  const next = seconds
    ? clampTime(snapToFrame(base + seconds))
    : clampTime(snapToFrame(base + frames / fps()));
  requestSeek(next);
}

function resetCrop() {
  if (!state.media) return;
  withHistory(() => {
    state.crop = defaultCrop({ w: state.media.displayWidth, h: state.media.displayHeight });
  });
  renderCrop();
  renderFields();
}

async function transcribe() {
  if (!state.media || state.busy) return;
  if (!state.whisper || !state.whisper.available) {
    setStatus('faster-whisper não encontrado.', true);
    return;
  }

  // Every area gets its own captions; a single one is just the common case.
  const targets = state.areas
    .map((area, index) => ({ area, index }))
    .filter(({ area }) => area.trimOut - area.trimIn > 0.05);
  if (targets.length === 0) {
    setStatus('Nenhuma área longa o bastante para transcrever.', true);
    return;
  }

  stopPlayback();
  // Captions are laid out for the final output, which every area is fitted to.
  const out = globalOutputSize();
  const model = state.whisper.model;
  const failures = [];
  state.busy = true;
  renderAll();

  for (const [position, { area, index }] of targets.entries()) {
    const suffix = index === 0 ? '' : `_area${index + 1}`;
    setStatus(
      `Transcrevendo área ${index + 1}/${state.areas.length} (${position + 1}/${targets.length}) com ${model}…`,
    );
    try {
      const result = await invoke('transcribe', {
        path: state.media.path,
        start: area.trimIn,
        end: area.trimOut,
        outputWidth: out.w,
        outputHeight: out.h,
        suffix,
        captionY: state.captionY,
      });
      area.subtitles = { ...result, start: area.trimIn, end: area.trimOut };
    } catch (err) {
      // Keep any previous captions: a failed retry must not destroy working ones.
      failures.push(`área ${index + 1}: ${err}`);
      logFrontend('error', `transcribe area ${index + 1} failed: ${err}`);
    }
  }

  ui.subtitleMode.value = 'burn';
  state.busy = false;
  renderAll();
  saveProjectNow();
  resumeIfAutoPlay();

  if (failures.length === 0) {
    const words = state.areas.reduce(
      (sum, area) => sum + (area.subtitles ? area.subtitles.words : 0),
      0,
    );
    setStatus(`${targets.length} área(s) transcrita(s) · ${words} palavras · legenda queimada.`);
  } else {
    setStatus(`Transcrição falhou em ${failures.join(' · ')}`, true);
  }
}

async function refreshShell() {
  try {
    ui.shell.checked = await invoke('shell_installed');
  } catch (err) {
    console.warn('shell state', err);
  }
}

async function setShell(enabled) {
  try {
    const message = await invoke('set_shell', { enabled });
    setStatus(message);
    ui.shell.checked = await invoke('shell_installed');
  } catch (err) {
    setStatus(`Registro do Windows: ${err}`, true);
    ui.shell.checked = !enabled;
  }
}

async function save(format = 'mp4') {
  if (!state.media || state.busy) return;

  const ordered = orderedAreas();
  const empty = ordered.find((area) => area.trimOut - area.trimIn <= 1e-6);
  if (empty) {
    setStatus('Uma das áreas está vazia: ajuste o início e o fim.', true);
    return;
  }
  stopPlayback();

  const mode = ui.subtitleMode.value;
  if (mode !== 'none') {
    if (format === 'gif' && mode === 'embed') {
      setStatus('GIF não aceita legenda embutida: escolha queimada.', true);
      return;
    }
    if (mode === 'embed' && ordered.length > 1) {
      setStatus('Legenda embutida só funciona com uma área. Use queimada.', true);
      return;
    }
    const missing = state.areas
      .map((area, index) => ({ area, index }))
      .filter(({ area }) => !area.subtitles)
      .map(({ index }) => index + 1);
    if (missing.length) {
      setStatus(`Sem transcrição nas áreas ${missing.join(', ')}. Clique em Transcrever.`, true);
      return;
    }
    const stale = state.areas
      .map((area, index) => ({ area, index }))
      .filter(({ area }) => Math.abs(area.subtitles.start - area.trimIn) > 0.05)
      .map(({ index }) => index + 1);
    if (stale.length) {
      setStatus(
        `A legenda das áreas ${stale.join(', ')} foi feita para outro início. Transcreva de novo.`,
        true,
      );
      return;
    }
  }

  state.busy = true;
  state.exportFormat = format;
  ui.progressWrap.hidden = false;
  ui.progress.style.width = '0%';
  setStatus(format === 'gif' ? 'Gerando GIF… 0%' : 'Codificando… 0%');
  renderAll();

  try {
    await invoke('start_export', {
      payload: {
        source: state.media.path,
        // The flat fields describe the first area; `segments` carries all of them.
        startSeconds: ordered[0].trimIn,
        endSeconds: ordered[0].trimOut,
        crop: ordered[0].crop,
        displayWidth: state.media.displayWidth,
        displayHeight: state.media.displayHeight,
        rotation: state.media.rotation,
        // All tracks travel to Rust; none is dropped on the way.
        audioStreams: state.media.audioStreams || [],
        primaryAudio: primaryAudioIndex(),
        segments: ordered.map((area) => ({
          startSeconds: area.trimIn,
          endSeconds: area.trimOut,
          crop: area.crop,
          subtitleFile: mode === 'burn' && area.subtitles ? area.subtitles.ass : null,
        })),
        format,
        subtitleMode: mode,
        subtitleFile: mode === 'embed' ? ordered[0].subtitles.srt : null,
        subtitleLanguage: ordered[0].subtitles ? ordered[0].subtitles.language : '',
        // The overlay is global: every area gets the same source and canvas-relative destination.
        overlay: state.overlay && state.overlay.enabled
          ? { source: state.overlay.source, dest: state.overlay.dest }
          : null,
        background: state.background,
      },
    });
  } catch (err) {
    state.busy = false;
    ui.progressWrap.hidden = true;
    setStatus(`Exportação: ${err}`, true);
    renderAll();
  }
}

// ------------------------------------------------------------------ events

async function wire() {
  ui.open.addEventListener('click', openDialog);
  ui.play.addEventListener('click', togglePlayback);
  ui.mute.addEventListener('click', toggleMute);
  ui.volume.addEventListener('input', () => {
    video.volume = Number(ui.volume.value);
    if (video.volume > 0) video.muted = false;
    updateVolumeUi();
  });
  video.addEventListener('volumechange', updateVolumeUi);
  ui.prev.addEventListener('click', () => step(-1, 0));
  ui.next.addEventListener('click', () => step(1, 0));
  ui.reset.addEventListener('click', resetCrop);
  ui.save.addEventListener('click', () => save('mp4'));
  ui.saveGif.addEventListener('click', () => save('gif'));
  ui.transcribe.addEventListener('click', transcribe);
  ui.cancel.addEventListener('click', async () => {
    setStatus('Cancelando…');
    await invoke('cancel_export');
  });

  // Settings: a centred dialog, closed by the ✕, a click on the backdrop or Escape.
  const closeSettings = () => { ui.settingsOverlay.hidden = true; };
  ui.settings.addEventListener('click', () => {
    ui.settingsOverlay.hidden = !ui.settingsOverlay.hidden;
  });
  ui.settingsClose.addEventListener('click', closeSettings);
  ui.openLog.addEventListener('click', async () => {
    try {
      await invoke('open_log');
      setStatus('Log aberto no Explorador.');
    } catch (err) {
      setStatus(`Log: ${err}`, true);
    }
  });
  ui.settingsOverlay.addEventListener('pointerdown', (event) => {
    if (event.target === ui.settingsOverlay) closeSettings();
  });
  ui.shell.addEventListener('change', () => setShell(ui.shell.checked));
  ui.overlay.addEventListener('change', () => {
    if (!state.media) return;
    withHistory(() => {
      const frame = { w: state.media.displayWidth, h: state.media.displayHeight };
      // Re-enabling an old overlay clamps it back into the current canvas, so a destination
      // left behind by an earlier crop can never become unreachable.
      state.overlay = sanitizeOverlay(state.overlay, frame, state.crop)
        || defaultOverlay();
      state.overlay.enabled = ui.overlay.checked;
    });
    renderAll();
    setStatus(ui.overlay.checked
      ? 'Overlay ligado: arraste a caixa ciano (origem) no vídeo e a caixa âmbar (destino) na saída.'
      : 'Overlay desligado.');
  });
  ui.blur.addEventListener('change', () => {
    if (!state.media) return;
    withHistory(() => {
      state.background = ui.blur.checked ? 'blur' : 'black';
    });
    renderCrop();
    renderFields();
    setStatus(ui.blur.checked
      ? 'Fundo desfocado quando o recorte sai do vídeo.'
      : 'Fundo preto quando o recorte sai do vídeo.');
  });
  ui.subtitleMode.addEventListener('change', () => {
    // Use the live cursor position: the mode can change while the video is playing, and the
    // caption must appear where the playhead is now, not where it was when the menu was opened.
    if (state.playing) state.playhead = video.currentTime;
    renderFields();
    renderCrop();
    renderSubtitlePreview();
    saveProjectNow();
  });
  ui.primaryAudio.addEventListener('change', async () => {
    await switchPreviewAudio();
    saveProjectNow();
  });

  cropbox.addEventListener('pointerdown', onCropPointerDown);
  cropbox.addEventListener('pointermove', onCropPointerMove);
  cropbox.addEventListener('pointerup', onCropPointerUp);
  cropbox.addEventListener('pointercancel', onCropPointerUp);

  // Overlay boxes get their eight handles once; both are free-aspect and stay inside their bounds.
  const handleNames = ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'];
  for (const box of [overlaySrcBox, overlayDstBox]) {
    for (const name of handleNames) {
      const handle = document.createElement('div');
      handle.className = 'handle';
      handle.dataset.h = name;
      box.appendChild(handle);
    }
    box.addEventListener('pointerdown', onOverlayPointerDown);
    box.addEventListener('pointermove', onOverlayPointerMove);
    box.addEventListener('pointerup', onOverlayPointerUp);
    box.addEventListener('pointercancel', onOverlayPointerUp);
  }

  // Shift+drag draws another area on the picture; ghosts activate or delete theirs.
  stage.addEventListener('pointerdown', onStagePointerDown);
  stage.addEventListener('pointermove', onStagePointerMove);
  stage.addEventListener('pointerup', onStagePointerUp);
  stage.addEventListener('pointercancel', onStagePointerUp);
  ghosts.addEventListener('pointerdown', onGhostPointerDown);
  captionZone.addEventListener('pointerdown', onCaptionZonePointerDown);
  captionZone.addEventListener('pointermove', onCaptionZonePointerMove);
  captionZone.addEventListener('pointerup', onCaptionZonePointerUp);
  captionZone.addEventListener('pointercancel', onCaptionZonePointerUp);

  // The hint line follows the pointer: crop shortcuts over the picture, timeline ones over it.
  stage.addEventListener('pointermove', () => {
    if (state.hover !== 'video') { state.hover = 'video'; renderHint(); }
  });
  stage.addEventListener('pointerleave', () => {
    if (state.hover === 'video') { state.hover = null; renderHint(); }
  });
  timeline.addEventListener('pointermove', (event) => {
    if (state.hover !== 'timeline') { state.hover = 'timeline'; renderHint(); }
    const index = areaAt(timelineTimeAt(event.clientX));
    if (index !== state.hoverBand) {
      state.hoverBand = index;
      renderBands(timeToPx);
    }
    renderBandTip();
  });
  timeline.addEventListener('pointerleave', () => {
    if (state.hover === 'timeline') { state.hover = null; renderHint(); }
    if (state.hoverBand !== -1 || !bandTip.hidden) {
      state.hoverBand = -1;
      bandTip.hidden = true;
      renderBands(timeToPx);
    }
  });

  timeline.addEventListener('pointerdown', onTimelinePointerDown);
  timeline.addEventListener('pointermove', onTimelinePointerMove);
  timeline.addEventListener('pointerup', onTimelinePointerUp);
  timeline.addEventListener('pointercancel', onTimelinePointerUp);
  // Zoom with the wheel, anchored at the pointer. Not passive: the page must not scroll.
  timeline.addEventListener('wheel', onTimelineWheel, { passive: false });

  ruler.addEventListener('pointerdown', onRulerPointerDown);
  ruler.addEventListener('pointermove', onRulerPointerMove);
  ruler.addEventListener('pointerup', onRulerPointerUp);
  ruler.addEventListener('pointercancel', onRulerPointerUp);
  ruler.addEventListener('dblclick', (event) => {
    event.preventDefault();
    resetView();
  });
  zoomBadge.addEventListener('click', (event) => {
    event.stopPropagation();
    resetView();
  });

  video.addEventListener('timeupdate', () => {
    if (!state.playing) return;
    state.playhead = video.currentTime;
    renderTimeline();
  });
  video.addEventListener('seeked', () => {
    if (state.drag && state.drag.kind !== 'crop') return; // a drag owns the playhead
    state.playhead = video.currentTime;
    syncBlurVideo(true);
    drawOverlayPreview();
    renderTimeline();
  });
  // Reaching the end of the file is the same as reaching the end marker: loop, never stop.
  // Free playback has no area to loop into, so it stops there.
  video.addEventListener('ended', () => {
    if (!state.playing) return;
    if (state.playTo !== null) {
      stopPlayback();
      return;
    }
    video.currentTime = state.trimIn;
    state.playhead = state.trimIn;
    video.play().catch(() => {});
  });
  video.addEventListener('loadedmetadata', renderAll);
  video.addEventListener('loadeddata', () => { drawOverlayPreview(); syncBlurVideo(true); });
  // Opening progress: the player knows how much it has read; nothing else before the first frame does.
  video.addEventListener('progress', updateOpeningProgress);
  video.addEventListener('loadedmetadata', updateOpeningProgress);
  video.addEventListener('durationchange', updateOpeningProgress);
  videoBlur.addEventListener('loadedmetadata', () => syncBlurVideo(true));
  videoBlur.addEventListener('canplay', () => syncBlurVideo(true));

  window.addEventListener('resize', () => { renderCrop(); renderTimeline(); });

  document.addEventListener('keydown', (e) => {
    // Ctrl held over the timeline means "this click deletes the area".
    if ((e.key === 'Control' || e.key === 'Meta') && !state.ctrlDown) {
      state.ctrlDown = true;
      renderBands(timeToPx);
    }
    // Shift held over a band means "a drag here moves the area".
    if (e.key === 'Shift' && !state.shiftDown) {
      state.shiftDown = true;
      renderBands(timeToPx);
    }

    // Modifiers must take effect without waiting for the next mouse move.
    if ((e.key === 'Alt' || e.key === 'Shift') && state.drag && state.drag.kind === 'crop'
      && state.lastCropPointer) {
      e.preventDefault();
      updateCropDrag(state.lastCropPointer.x, state.lastCropPointer.y, e.shiftKey, e.altKey);
      return;
    }

    const tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
    if (!state.media) return;

    // Undo / redo. Inside a text field the browser's own undo wins (handled above).
    if (e.ctrlKey || e.metaKey) {
      const key = e.key.toLowerCase();
      if (key === 'z') {
        e.preventDefault();
        if (e.shiftKey) redo();
        else undo();
        return;
      }
      if (key === 'y') {
        e.preventDefault();
        redo();
        return;
      }
    }

    const shift = e.shiftKey;
    switch (e.key) {
      case ' ':
        e.preventDefault();
        togglePlayback();
        break;
      case 'ArrowLeft':
        e.preventDefault();
        step(shift ? 0 : -1, shift ? -1 : 0);
        break;
      case 'ArrowRight':
        e.preventDefault();
        step(shift ? 0 : 1, shift ? 1 : 0);
        break;
      case 'i': case 'I': setIn(); break;
      case 'o': case 'O': setOut(); break;
      case 'm': case 'M': toggleMute(); break;
      case 'r': case 'R': resetCrop(); break;
      case 'n': case 'N': newAreaAfterActive(); break;
      case 'Delete': case 'Backspace':
        e.preventDefault();
        deleteArea(state.active);
        break;
      case 'Tab':
        e.preventDefault();
        cycleArea(shift ? -1 : 1);
        break;
      case 'Escape':
        ui.settingsOverlay.hidden = true;
        break;
      default:
        // 1..9 jump straight to an area.
        if (/^[1-9]$/.test(e.key)) {
          e.preventDefault();
          activateArea(Number(e.key) - 1);
        }
        break;
    }
  });

  document.addEventListener('keyup', (e) => {
    if ((e.key === 'Control' || e.key === 'Meta') && state.ctrlDown) {
      state.ctrlDown = false;
      renderBands(timeToPx);
    }
    if (e.key === 'Shift' && state.shiftDown) {
      state.shiftDown = false;
      renderBands(timeToPx);
    }
    if ((e.key === 'Alt' || e.key === 'Shift') && state.drag && state.drag.kind === 'crop'
      && state.lastCropPointer) {
      updateCropDrag(state.lastCropPointer.x, state.lastCropPointer.y, e.shiftKey, e.altKey);
    }
  });

  // A window that loses focus never delivers the keyup: drop the modifier state instead.
  window.addEventListener('blur', () => {
    if (!state.ctrlDown && !state.shiftDown) return;
    state.ctrlDown = false;
    state.shiftDown = false;
    renderBands(timeToPx);
  });

  // Right-click on the timeline is a command (set the end), never a browser menu.
  document.addEventListener('contextmenu', (e) => e.preventDefault());

  // Tauri drag-and-drop gives real file paths, which HTML5 drag events do not.
  try {
    await tauri.webview.getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload && event.payload.type === 'drop' && event.payload.paths.length) {
        openPath(event.payload.paths[0]);
      }
    });
  } catch (err) {
    console.warn('drag-drop unavailable', err);
  }

  // Registration is async: awaiting it is what makes the first event reachable.
  await tauri.event.listen('export-progress', (event) => {
    const percent = event.payload.percent || 0;
    ui.progress.style.width = `${percent}%`;
    const speed = event.payload.speed > 0 ? ` · ${event.payload.speed.toFixed(2)}x` : '';
    const label = state.exportFormat === 'gif' ? 'Gerando GIF' : 'Codificando';
    setStatus(`${label}… ${percent.toFixed(0)}%${speed}`);
  });

  await tauri.event.listen('export-done', (event) => {
    state.busy = false;
    ui.progressWrap.hidden = true;
    renderAll();
    const p = event.payload;
    if (p.ok) {
      setStatus(`Salvo em ${p.path}`);
    } else if (p.cancelled) {
      setStatus('Cancelado.');
    } else {
      setStatus(`ffmpeg falhou: ${p.error}`, true);
    }
    // Encoding paused the picture; unless the user stopped it, it keeps playing.
    resumeIfAutoPlay();
  });
}

// ------------------------------------------------------------------ boot

async function boot() {
  try {
    await wire();
  } catch (err) {
    console.error('wire failed', err);
    if (window.__UITEST__) {
      try { await invoke('report', { msg: `FAIL wire ${err}` }); } catch { /* core unavailable */ }
    }
  }
  renderAll();

  try {
    const info = await invoke('app_info');
    ui.encoder.textContent = info.nvenc ? 'GPU (NVENC)' : 'CPU (libx264)';
    ui.settingsInfo.textContent = `ClipCrop ${info.version} · ${info.nvenc ? 'NVENC' : 'libx264'} · log: ${info.log_path}`;
    if (!info.ffmpeg) {
      setStatus('ffmpeg/ffprobe não encontrado no PATH.', true);
    }
    console.log('log:', info.log_path);
  } catch (err) {
    setStatus(`Não foi possível falar com o núcleo: ${err}`, true);
  }

  await refreshShell();

  // faster-whisper is optional: the button only lights up when the interpreter is found.
  try {
    state.whisper = await invoke('whisper_status');
    ui.transcribe.title = state.whisper.available
      ? `Transcreve a seleção com faster-whisper (${state.whisper.model}, ${state.whisper.language})`
      : `faster-whisper indisponível: ${state.whisper.detail}`;
    if (!state.whisper.available) {
      console.warn('whisper:', state.whisper.detail);
    }
  } catch (err) {
    state.whisper = { available: false, detail: String(err) };
  }
  renderAll();

  // A hidden self-check takes priority: it drives the UI itself.
  if (window.__UITEST__) {
    await runSelfTest(window.__STARTUP__ || '');
    return;
  }

  // File passed on the command line (shell verb) or by the Rust setup hook.
  if (window.__STARTUP__) {
    openPath(window.__STARTUP__);
  }
}

// ------------------------------------------------------------------ self test (hidden window)

async function runSelfTest(clip) {
  const report = (msg) => invoke('report', { msg });
  let failed = false;
  const check = (name, ok, detail = '') => {
    if (!ok) failed = true;
    return report(`${ok ? 'ok' : 'FAIL'} ${name}${detail ? ' ' + detail : ''}`);
  };

  // Which globals the webview actually exposes (diagnoses API drift between Tauri versions).
  const keys = Object.keys(window.__TAURI__ || {}).sort().join(',');
  await report(`info globals ${keys}`);

  // The editor starts maximized. Measured, not assumed: a hidden window may report otherwise.
  try {
    const current = window.__TAURI__.window.getCurrentWindow();
    const maximized = await current.isMaximized();
    await report(`info window maximized=${maximized} size=${window.innerWidth}x${window.innerHeight}`);
  } catch (err) {
    await report(`info window state unavailable: ${err}`);
  }

  // Pure geometry, mirroring clipcrop-core::crop_math (same cases as the Rust tests).
  const frame = { w: 1920, h: 1080 };
  const clamped = clampCrop({ x: 3, y: 7, w: 1919, h: 1075 }, frame);
  await check('clamp even', clamped.x % 2 === 0 && clamped.w % 2 === 0 && clamped.x + clamped.w <= 1920, JSON.stringify(clamped));
  const big = clampCrop({ x: 0, y: 0, w: 5000, h: 5000 }, frame);
  await check('clamp oversized', big.w === 1920 && big.h === 1080);
  const tiny = clampCrop({ x: 100, y: 100, w: 2, h: 2 }, frame);
  await check('clamp minimum', tiny.w === MIN_CROP && tiny.h === MIN_CROP);
  const resized = resizeCrop({ x: 100, y: 100, w: 400, h: 400 }, frame, 'se', 100, 50, null);
  await check('resize se', resized.x === 100 && resized.y === 100 && resized.w === 500 && resized.h === 450, JSON.stringify(resized));
  const shrunk = resizeCrop({ x: 100, y: 100, w: 400, h: 400 }, frame, 'e', -1000, 0, null);
  await check('resize minimum', shrunk.w === MIN_CROP);
  const aspected = resizeCrop({ x: 0, y: 0, w: 400, h: 200 }, frame, 'se', 200, 300, 2);
  await check('resize aspect', Math.abs(aspected.w / aspected.h - 2) < 0.05, JSON.stringify(aspected));

  // A crop may leave the picture to make room for an overlay; it keeps a visible strip.
  const extended = clampCanvasCrop({ x: 656, y: -400, w: 608, h: 1880 }, frame);
  await check('canvas crop leaves the picture',
    extended.x === 656 && extended.y === -400 && extended.w === 608 && extended.h === 1880,
    JSON.stringify(extended));
  const pulled = clampCanvasCrop({ x: -5000, y: -5000, w: 608, h: 1080 }, frame);
  await check('canvas crop keeps a visible strip',
    pulled.x === MIN_CROP - 608 && pulled.y === MIN_CROP - 1080,
    JSON.stringify(pulled));
  const outsideResize = resizeCrop(
    { x: 656, y: 0, w: 608, h: 1080 }, frame, 'n', 0, -200, null, false, true,
  );
  await check('resize can leave the picture',
    outsideResize.y === -200 && outsideResize.h === 1280, JSON.stringify(outsideResize));

  // Default is a centre resize; Alt anchors the opposite edge.
  const centred = resizeCrop({ x: 100, y: 100, w: 400, h: 400 }, frame, 'se', 100, 50, null, true);
  await check('centre resize grows both ways',
    centred.x === 0 && centred.y === 50 && centred.w === 600 && centred.h === 500,
    JSON.stringify(centred));
  const anchored = resizeCrop({ x: 100, y: 100, w: 400, h: 400 }, frame, 'se', 100, 50, null, false);
  await check('anchored resize keeps the origin',
    anchored.x === 100 && anchored.y === 100 && anchored.w === 500 && anchored.h === 450,
    JSON.stringify(anchored));

  const vertical = defaultCrop({ w: 1920, h: 1080 });
  await check('default crop is 9:16', vertical.w === 606 && vertical.h === 1080 && vertical.x === 656,
    JSON.stringify(vertical));
  const alreadyVertical = defaultCrop({ w: 1080, h: 1920 });
  await check('a vertical frame keeps its full height',
    alreadyVertical.w === 1080 && alreadyVertical.h === 1920, JSON.stringify(alreadyVertical));

  await check('time format', formatTime(61.5) === '01:01.500', formatTime(61.5));
  await check('time parse', parseTime('1:02') === 62 && parseTime('2.5') === 2.5);
  await check('full frame', isFullFrame(fullFrame(frame), frame));
  await check('output size', outputSize({ x: 0, y: 0, w: 1520, h: 880 }).w === 1520
    && outputSize({ x: 0, y: 0, w: 2160, h: 2160 }).w === 1920
    && outputSize({ x: 0, y: 0, w: 3840, h: 2160 }).h === 1080,
  `1520->${outputSize({ x: 0, y: 0, w: 1520, h: 880 }).w} `
    + `2160->${outputSize({ x: 0, y: 0, w: 2160, h: 2160 }).w} `
    + `4k16:9->${outputSize({ x: 0, y: 0, w: 3840, h: 2160 }).h}`);

  if (!clip) {
    await report('no clip given, skipping media checks');
    await invoke('uitest_done', { failed });
    return;
  }

  // Media checks through the real commands and the real <video> element.
  try {
    const media = await invoke('probe', { path: clip });
    await check('probe', media.codedWidth > 0 && media.duration > 0,
      `${media.displayWidth}x${media.displayHeight} dur=${media.duration.toFixed(3)} audio=${media.hasAudio}`);

    // Mirror what openPath() does, so the real render path is exercised.
    state.media = media;
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: 0,
      trimOut: media.duration,
      subtitles: null,
    }];
    state.active = 0;
    state.nextAreaId = 2;
    state.playhead = 0;
    populateAudio(media);
    showMediaSummary(media);
    // Use the same preview path the real open uses (MKV/AVI/TS get a cached MP4 remux).
    const prepared = await invoke('prepare_preview', { path: clip });
    setPreviewSource(tauri.core.convertFileSrc(prepared.path));
    renderAll();

    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('metadata timeout')), 15000);
      video.addEventListener('loadedmetadata', () => { clearTimeout(timer); resolve(); }, { once: true });
      video.addEventListener('error', () => { clearTimeout(timer); reject(new Error('video error ' + (video.error && video.error.code))); }, { once: true });
    });
    await check('video metadata', video.videoWidth === media.displayWidth && video.videoHeight === media.displayHeight,
      `${video.videoWidth}x${video.videoHeight}`);
    await check('video duration', Math.abs(video.duration - media.duration) < 0.2, `${video.duration.toFixed(3)}`);

    // The fields bar is a compact readout, not a form.
    await check('fields bar summarises the area',
      ui.areaLabel.textContent === `Área 1/${state.areas.length}`
        && ui.duration.textContent === shortDuration(state.trimOut - state.trimIn)
        && ui.output.textContent === `${state.crop.w}×${state.crop.h}`
        && ui.mediaLabel.textContent.includes(`${media.displayWidth}×${media.displayHeight}`),
      `area="${ui.areaLabel.textContent}" length="${ui.duration.textContent}" `
        + `out="${ui.output.textContent}" media="${ui.mediaLabel.textContent}"`);

    // The poster is the still shown while a slow video is still opening.
    const still = await invoke('poster', { path: clip, seconds: 0 });
    await check('poster frame is written for slow opens',
      typeof still === 'string' && still.endsWith('.png'), still);

    // The preview command must answer even when there is nothing to remux.
    const preview = await invoke('preview_audio', {
      path: clip,
      primaryAudio: (media.audioStreams[0] || { index: 0 }).index,
    });
    await check('preview audio keeps the original when the track is already first',
      preview.remuxed === false && preview.path === clip, JSON.stringify(preview));

    // Audio must be live by default; the self-test mutes right after for the hidden run.
    await check('audio unmuted by default', video.muted === false && video.volume === 1,
      `muted=${video.muted} volume=${video.volume}`);
    video.muted = true; // never make noise during a hidden check

    await seekTo(Math.min(0.5, media.duration / 2), true);
    await check('seek', Math.abs(video.currentTime - Math.min(0.5, media.duration / 2)) < 0.2, `${video.currentTime.toFixed(3)}`);

    // Timeline semantics with areas: inside scrubs, outside extends, Shift+drag adds one.
    // The window is hidden during --uitest, so layout is stubbed: this checks the handler math.
    const fakeRect = { left: 0, top: 0, right: 800, bottom: 20, width: 800, height: 20, x: 0, y: 0 };
    const realRect = track.getBoundingClientRect.bind(track);
    track.getBoundingClientRect = () => fakeRect;

    const at = (fraction) => fakeRect.left + fakeRect.width * fraction;
    const fire = (type, button, clientX, modifiers = {}) => timeline.dispatchEvent(new PointerEvent(type, {
      button,
      buttons: type === 'pointerup' ? 0 : (button === 0 ? 1 : button === 2 ? 2 : 4),
      clientX,
      clientY: fakeRect.top + fakeRect.height / 2,
      bubbles: true,
      cancelable: true,
      pointerId: 1,
      ...modifiers,
    }));

    // Two areas with a gap, so "inside" and "outside" are both unambiguous.
    const areaA = () => ({
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: media.duration * 0.2,
      trimOut: media.duration * 0.4,
      subtitles: null,
    });
    const areaB = () => ({
      id: 2,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: media.duration * 0.6,
      trimOut: media.duration * 0.8,
      subtitles: null,
    });
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();

    // Left inside the second area edits that area, not the active one.
    fire('pointerdown', 0, at(0.7));
    await check('left inside an area sets its start',
      Math.abs(state.areas[1].trimIn - media.duration * 0.7) < 0.2
        && Math.abs(state.areas[0].trimIn - media.duration * 0.2) < 0.02,
      `area2.in=${state.areas[1].trimIn.toFixed(3)} area1.in=${state.areas[0].trimIn.toFixed(3)}`);
    await check('clicking an area makes it active', state.active === 1,
      `active=${state.active + 1}/${state.areas.length}`);
    fire('pointerup', 0, at(0.7));
    stopPlayback();

    fire('pointerdown', 2, at(0.75));
    await check('right inside an area sets its end',
      Math.abs(state.areas[1].trimOut - media.duration * 0.75) < 0.2,
      `area2.out=${state.areas[1].trimOut.toFixed(3)}`);
    fire('pointerup', 2, at(0.75));
    stopPlayback();

    // Outside the areas, the nearest one grows to include the click.
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();

    fire('pointerdown', 0, at(0.1));
    await check('click left of an area moves its start',
      Math.abs(state.areas[0].trimIn - media.duration * 0.1) < 0.2,
      `area1.in=${state.areas[0].trimIn.toFixed(3)}`);
    fire('pointerup', 0, at(0.1));
    stopPlayback();

    fire('pointerdown', 2, at(0.9));
    await check('right click right of an area moves its end',
      Math.abs(state.areas[1].trimOut - media.duration * 0.9) < 0.2,
      `area2.out=${state.areas[1].trimOut.toFixed(3)}`);
    fire('pointerup', 2, at(0.9));
    stopPlayback();

    // Middle click moves only the playhead — inside an area — and plays from there on release.
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();
    stopPlayback();
    const middleIn = state.areas[0].trimIn;
    const middleOut = state.areas[0].trimOut;
    fire('pointerdown', 1, at(0.3));
    await check('middle click keeps the area untouched',
      state.areas[0].trimIn === middleIn && state.areas[0].trimOut === middleOut
        && Math.abs(state.playhead - media.duration * 0.3) < 0.2,
      `in=${state.areas[0].trimIn.toFixed(3)} head=${state.playhead.toFixed(3)}`);
    fire('pointerup', 1, at(0.3));
    await new Promise((r) => setTimeout(r, 200));
    await check('middle release plays from the cursor',
      state.playing && Math.abs(video.currentTime - media.duration * 0.3) < 0.4,
      `playing=${state.playing} t=${video.currentTime.toFixed(2)}`);
    stopPlayback();

    // Middle click outside every area plays freely from the click: no area to loop into.
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();
    stopPlayback();
    fire('pointerdown', 1, at(0.9));
    fire('pointerup', 1, at(0.9));
    await new Promise((r) => setTimeout(r, 300));
    await check('middle click outside an area plays from the click',
      state.playing && state.playTo === duration()
        && Math.abs(video.currentTime - media.duration * 0.9) < 0.6,
      `playing=${state.playing} playTo=${state.playTo} t=${video.currentTime.toFixed(2)}`);
    stopPlayback();

    // Middle click inside another area plays that area, not the active one.
    state.active = 0;
    renderAll();
    fire('pointerdown', 1, at(0.7));
    fire('pointerup', 1, at(0.7));
    await new Promise((r) => setTimeout(r, 150));
    await check('middle click inside an area loops in that area',
      state.active === 1 && state.playTo === null && state.playing,
      `active=${state.active + 1} playTo=${state.playTo} playing=${state.playing}`);
    stopPlayback();

    // Shift+drag on a band moves the area, keeping its length.
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();
    stopPlayback();
    const moveIn = state.areas[0].trimIn;
    const moveLength = state.areas[0].trimOut - state.areas[0].trimIn;
    fire('pointerdown', 0, at(0.3), { shiftKey: true });
    fire('pointermove', 0, at(0.35), { shiftKey: true });
    fire('pointerup', 0, at(0.35), { shiftKey: true });
    await check('shift+drag moves the area and keeps its length',
      state.areas[0].trimIn > moveIn + 0.1
        && Math.abs((state.areas[0].trimOut - state.areas[0].trimIn) - moveLength) < 1e-6,
      `in ${moveIn.toFixed(3)} -> ${state.areas[0].trimIn.toFixed(3)} len=${(state.areas[0].trimOut - state.areas[0].trimIn).toFixed(3)}`);
    undo();
    await check('moving an area is undoable',
      Math.abs(state.areas[0].trimIn - moveIn) < 1e-6,
      `in=${state.areas[0].trimIn.toFixed(3)} expected=${moveIn.toFixed(3)}`);

    // Each band carries its own length, milliseconds included.
    const bandLabel = bands.querySelector('.band-label');
    const expectedLength = state.areas[0].trimOut - state.areas[0].trimIn;
    await check('band shows the clip length',
      !!bandLabel && bandLabel.textContent === shortDuration(expectedLength)
        && /\d\.\d{3}s$/.test(bandLabel.textContent),
      `text="${bandLabel && bandLabel.textContent}" expected=${shortDuration(expectedLength)}`);

    // Length colours: 30 s, 60 s and 90 s are the thresholds.
    await check('length colours follow the limits',
      lengthClass(20) === '' && lengthClass(30) === ''
        && lengthClass(31) === 'warn' && lengthClass(60) === 'warn'
        && lengthClass(61) === 'long' && lengthClass(90) === 'long'
        && lengthClass(91) === 'over',
      [20, 30, 31, 60, 61, 90, 91].map((s) => `${s}:${lengthClass(s) || 'ok'}`).join(' '));

    const keepIn = state.areas[0].trimIn;
    const keepOut = state.areas[0].trimOut;
    state.areas[0].trimOut = keepIn + 95;
    renderAll();
    const overBand = bands.children[0];
    await check('a band over 90 s turns red',
      overBand.classList.contains('over') && !overBand.classList.contains('warn'),
      `class="${overBand.className}"`);
    state.areas[0].trimOut = keepOut;
    renderAll();

    // Ctrl over a band marks the area a click would delete.
    state.areas = [areaA(), areaB()];
    state.active = 0;
    renderAll();
    const hover = (fraction) => timeline.dispatchEvent(new PointerEvent('pointermove', {
      clientX: at(fraction),
      clientY: fakeRect.top + fakeRect.height / 2,
      bubbles: true,
      pointerId: 1,
    }));
    hover(0.3);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Control', bubbles: true }));
    const hoveredBand = bands.children[0];
    await check('ctrl+hover outlines the area that would be deleted',
      state.hoverBand === 0 && hoveredBand.classList.contains('deleting'),
      `hover=${state.hoverBand} class="${hoveredBand.className}"`);
    document.dispatchEvent(new KeyboardEvent('keyup', { key: 'Control', bubbles: true }));
    await check('releasing ctrl clears the delete outline',
      !hoveredBand.classList.contains('deleting'), `class="${hoveredBand.className}"`);

    // Shift over a band marks it as movable, with a grab cursor.
    hover(0.3);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Shift', bubbles: true }));
    await check('shift+hover marks the band as movable',
      bands.children[0].classList.contains('moving') && timeline.classList.contains('move-ready'),
      `class="${bands.children[0].className}" timeline="${timeline.className}"`);
    document.dispatchEvent(new KeyboardEvent('keyup', { key: 'Shift', bubbles: true }));
    await check('releasing shift clears the move outline',
      !bands.children[0].classList.contains('moving'), `class="${bands.children[0].className}"`);

    // A band too narrow for its label gets an instant tooltip instead.
    state.areas[1].trimIn = media.duration * 0.6;
    state.areas[1].trimOut = state.areas[1].trimIn + 0.02;
    renderAll();
    hover(0.6);
    await check('a narrow band shows its length in a tooltip',
      bandTip.hidden === false && bandTip.textContent === shortDuration(0.02),
      `hidden=${bandTip.hidden} text="${bandTip.textContent}"`);
    timeline.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true, pointerId: 1 }));
    await check('the tooltip disappears on leave', bandTip.hidden === true,
      `hidden=${bandTip.hidden}`);

    const areasBefore = state.areas.length;
    // Outside every area, Shift+drag still creates one (inside, it moves the area).
    fire('pointerdown', 0, at(0.45), { shiftKey: true });
    fire('pointermove', 0, at(0.55), { shiftKey: true });
    fire('pointerup', 0, at(0.55), { shiftKey: true });
    await check('shift+drag adds an area', state.areas.length === areasBefore + 1,
      `areas=${state.areas.length}`);
    await check('the new area becomes active', state.active === state.areas.length - 1,
      `active=${state.active + 1}/${state.areas.length}`);

    const beforeDelete = state.areas.length;
    fire('pointerdown', 0, at(0.37), { ctrlKey: true });
    await check('ctrl+click deletes the area under the pointer',
      state.areas.length === beforeDelete - 1, `areas=${state.areas.length}`);

    // The last area can never be deleted.
    state.areas = [state.areas[0]];
    state.active = 0;
    renderAll();
    fire('pointerdown', 0, at(0.2), { ctrlKey: true });
    await check('the last area survives ctrl+click', state.areas.length === 1,
      `areas=${state.areas.length}`);

    // Dragging the end marker must keep the playhead on it.
    state.areas[0].trimIn = media.duration * 0.2;
    state.areas[0].trimOut = media.duration * 0.8;
    renderAll();
    fire('pointerdown', 0, at(0.8));
    fire('pointermove', 0, at(0.6));
    await check('drag end keeps playhead on it',
      Math.abs(state.playhead - state.trimOut) < 0.05,
      `out=${state.trimOut.toFixed(3)} playhead=${state.playhead.toFixed(3)}`);
    fire('pointerup', 0, at(0.6));
    stopPlayback();

    // Zoom: the wheel must magnify around the pointer, and the ruler must show the scale.
    resetView();
    const wheel = (fraction, deltaY, modifiers = {}) => timeline.dispatchEvent(new WheelEvent('wheel', {
      deltaY,
      clientX: at(fraction),
      clientY: fakeRect.top + fakeRect.height / 2,
      bubbles: true,
      cancelable: true,
      ...modifiers,
    }));

    const anchorBefore = pxToTime(at(0.25) - fakeRect.left);
    wheel(0.25, -240);
    const anchorAfter = pxToTime(at(0.25) - fakeRect.left);
    await check('wheel zoom keeps the pointer time fixed',
      Math.abs(anchorAfter - anchorBefore) < 0.05,
      `before=${anchorBefore.toFixed(3)} after=${anchorAfter.toFixed(3)}`);
    await check('wheel zoom shrinks the visible span',
      state.view.end > 0 && viewSpan() < media.duration && zoomFactor() > 1,
      `span=${viewSpan().toFixed(3)} zoom=${zoomFactor().toFixed(2)}x`);

    const majorTicks = Array.from(ruler.querySelectorAll('.tick.major'));
    const tickLefts = majorTicks.map((node) => parseFloat(node.style.left));
    const gaps = tickLefts.slice(1).map((x, i) => x - tickLefts[i]);
    await check('the ruler labels a zoomed timeline',
      majorTicks.length >= 2 && gaps.every((g) => g >= 60),
      `${majorTicks.length} ticks, gaps=${gaps.map((g) => g.toFixed(0)).join(',')}`);

    const panStart = viewStart();
    const panSpan = viewSpan();
    wheel(0.5, 240, { shiftKey: true });
    await check('shift+wheel pans without changing the zoom',
      Math.abs(viewSpan() - panSpan) < 1e-6 && Math.abs(viewStart() - panStart) > 1e-6,
      `start ${panStart.toFixed(3)} -> ${viewStart().toFixed(3)} span=${viewSpan().toFixed(3)}`);

    // Dragging the ruler pans too, without touching the zoom.
    const rulerStart = viewStart();
    const rulerSpan = viewSpan();
    const rulerEvent = (type, fraction) => ruler.dispatchEvent(new PointerEvent(type, {
      button: 0,
      buttons: type === 'pointerup' ? 0 : 1,
      clientX: at(fraction),
      clientY: 4,
      bubbles: true,
      cancelable: true,
      pointerId: 1,
    }));
    rulerEvent('pointerdown', 0.5);
    rulerEvent('pointermove', 0.25);
    rulerEvent('pointerup', 0.25);
    await check('dragging the ruler pans the window',
      Math.abs(viewSpan() - rulerSpan) < 1e-6 && viewStart() > rulerStart,
      `start ${rulerStart.toFixed(3)} -> ${viewStart().toFixed(3)} span=${viewSpan().toFixed(3)}`);

    // Zoomed into the second half, a band that lives in the first one must be clipped.
    setView(media.duration * 0.5, media.duration * 0.25);
    await check('bands outside the window are clipped',
      parseFloat(bands.children[0].style.left) < 0,
      `band1.left=${bands.children[0].style.left}`);

    zoomBadge.click();
    await check('the zoom badge returns to the whole video',
      state.view.end === 0 && Math.abs(viewSpan() - media.duration) < 1e-6,
      `view=${JSON.stringify(state.view)} span=${viewSpan().toFixed(3)}`);

    track.getBoundingClientRect = realRect;
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: 0,
      trimOut: media.duration,
      subtitles: null,
    }];
    state.active = 0;
    renderAll();

    // Undo / redo over the selection and the crop.
    resetHistory();
    state.crop = defaultCrop({ w: media.displayWidth, h: media.displayHeight });
    renderAll();

    const key = (k, mods = {}) => document.dispatchEvent(new KeyboardEvent('keydown', {
      key: k, bubbles: true, cancelable: true, ...mods,
    }));

    state.playhead = media.duration * 0.5;
    setIn();
    const afterClick = state.trimIn;
    await check('selection changed before undo', afterClick > 0.5, `in=${afterClick.toFixed(3)}`);

    key('z', { ctrlKey: true });
    await check('ctrl+z restores the selection', Math.abs(state.trimIn) < 1e-6,
      `in=${state.trimIn.toFixed(3)}`);

    key('y', { ctrlKey: true });
    await check('ctrl+y redoes the selection', Math.abs(state.trimIn - afterClick) < 1e-6,
      `in=${state.trimIn.toFixed(3)}`);

    state.crop = { x: 0, y: 0, w: 320, h: 320 };
    renderCrop();
    resetCrop(); // real action, goes through withHistory()
    const afterResetCrop = { ...state.crop };
    const expectedReset = defaultCrop({ w: media.displayWidth, h: media.displayHeight });
    await check('reset crop goes back to 9:16',
      afterResetCrop.w === expectedReset.w && afterResetCrop.h === expectedReset.h,
      `${afterResetCrop.w}x${afterResetCrop.h}`);
    key('z', { ctrlKey: true });
    await check('ctrl+z restores the crop', state.crop.w === 320 && state.crop.h === 320,
      `${state.crop.w}x${state.crop.h}`);

    // Releasing an in/out marker starts playback: from the new start, or the tail before the end.
    track.getBoundingClientRect = () => fakeRect;
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: media.duration * 0.25,
      trimOut: media.duration * 0.75,
      subtitles: null,
    }];
    state.active = 0;
    renderAll();

    stopPlayback();
    fire('pointerdown', 0, at(0.25));
    fire('pointerup', 0, at(0.25));
    await new Promise((r) => setTimeout(r, 200));
    await check('releasing in starts playback',
      state.playing && video.currentTime >= state.trimIn - 0.15,
      `playing=${state.playing} t=${video.currentTime.toFixed(2)} in=${state.trimIn.toFixed(2)}`);
    stopPlayback();

    fire('pointerdown', 2, at(0.75));
    fire('pointerup', 2, at(0.75));
    await new Promise((r) => setTimeout(r, 200));
    const tailStart = Math.max(state.trimIn, state.trimOut - 2);
    await check('releasing out plays the tail',
      state.playing && video.currentTime >= tailStart - 0.15,
      `playing=${state.playing} t=${video.currentTime.toFixed(2)} tail=${tailStart.toFixed(2)}`);
    stopPlayback();
    track.getBoundingClientRect = realRect;

    // Playback loops at the end marker instead of stopping there.
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: 1.0,
      trimOut: 1.4,
      subtitles: null,
    }];
    state.active = 0;
    renderAll();
    await startPlayback(1.0, false);
    video.currentTime = 1.4;
    tickPlayback();
    await check('playback loops at the end of the area',
      state.playing === true && Math.abs(video.currentTime - 1.0) < 0.05,
      `playing=${state.playing} t=${video.currentTime.toFixed(3)}`);
    stopPlayback();

    // Pressing stop is the only thing that clears the intent to keep playing.
    await startPlayback(1.0, false);
    await togglePlayback();
    await check('pressing stop clears the autoplay intent',
      state.autoPlay === false && state.playing === false,
      `autoPlay=${state.autoPlay} playing=${state.playing}`);
    state.autoPlay = true;

    // Switching areas keeps the picture moving, from the new area's start.
    state.areas = [
      { id: 1, crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
        trimIn: 0.5, trimOut: 1.0, subtitles: null },
      { id: 2, crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
        trimIn: 2.0, trimOut: 2.5, subtitles: null },
    ];
    state.active = 0;
    state.autoPlay = true;
    renderAll();
    await startPlayback(0.5, false);
    activateArea(1);
    await new Promise((r) => setTimeout(r, 250));
    await check('switching areas keeps playing from the new start',
      state.playing && state.active === 1 && Math.abs(video.currentTime - 2.0) < 0.6,
      `playing=${state.playing} active=${state.active + 1} t=${video.currentTime.toFixed(2)}`);
    stopPlayback();

    resetHistory();
    state.areas = [{
      id: 1,
      crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
      trimIn: 0,
      trimOut: media.duration,
      subtitles: null,
    }];
    state.active = 0;
    renderAll();

    await video.play();
    await new Promise((r) => setTimeout(r, 400));
    const decoded = video.webkitVideoDecodedByteCount || 0;
    await check('decode', decoded > 0, `videoBytes=${decoded} audioBytes=${video.webkitAudioDecodedByteCount || 0}`);
    video.pause();

    // Crop guides + snap, with the stage layout stubbed (the window is hidden during --uitest).
    const stageRect = { left: 0, top: 0, right: 800, bottom: 450, width: 800, height: 450, x: 0, y: 0 };
    const realStageRect = stage.getBoundingClientRect.bind(stage);
    stage.getBoundingClientRect = () => stageRect;

    state.crop = { x: 0, y: 0, w: 320, h: 320 }; // 1:1, valid for a 640x360 frame
    renderCrop();
    // Use the editor's own mapping: the view fits the picture and the crop, with a margin for
    // the handles, so recomputing a plain letterbox here would drift.
    const fit = fittedRect();
    const cropScale = fit.scale;
    const fitX = fit.x;
    const fitY = fit.y;
    const toStageX = (x) => fitX + x * cropScale;
    const toStageY = (y) => fitY + y * cropScale;

    const seHandle = cropbox.querySelector('.handle[data-h="se"]');
    const cropEvent = (type, clientX, clientY, modifiers = {}) => new PointerEvent(type, {
      button: 0, buttons: type === 'pointerup' ? 0 : 1,
      clientX, clientY, bubbles: true, cancelable: true, pointerId: 2,
      ...modifiers,
    });
    const dragHandle = (handle, fromX, fromY, toX, toY, modifiers = {}) => {
      handle.dispatchEvent(cropEvent('pointerdown', fromX, fromY));
      handle.dispatchEvent(cropEvent('pointermove', toX, toY, modifiers));
      handle.dispatchEvent(cropEvent('pointerup', toX, toY));
    };

    // Centre resize is the default: the east edge moves both sides by the same amount.
    state.crop = { x: 200, y: 200, w: 320, h: 320 };
    renderCrop();
    const eHandle = cropbox.querySelector('.handle[data-h="e"]');
    const eY = toStageY(200 + 160);
    const eX = toStageX(200 + 320);
    dragHandle(eHandle, eX, eY, eX + 125 * cropScale, eY);
    const snappedRatio = state.crop.w / state.crop.h;
    await check('crop snaps to 16:9', Math.abs(snappedRatio - 16 / 9) < 0.01,
      `${state.crop.w}x${state.crop.h} ratio=${snappedRatio.toFixed(4)}`);
    await check('centre resize moved both edges', state.crop.w === 570
      && Math.abs((state.crop.x + state.crop.w / 2) - 360) <= 1,
      `x=${state.crop.x} w=${state.crop.w} centre=${state.crop.x + state.crop.w / 2}`);
    await check('guides visible while dragging',
      guides.querySelectorAll('.guide').length === 4,
      `count=${guides.querySelectorAll('.guide').length}`);
    await check('guides hidden after drag', guides.hidden === true, `hidden=${guides.hidden}`);

    // A free ratio must not snap.
    state.crop = { x: 200, y: 200, w: 320, h: 320 };
    renderCrop();
    eHandle.dispatchEvent(cropEvent('pointerdown', eX, eY));
    eHandle.dispatchEvent(cropEvent('pointermove', eX + 10 * cropScale, eY));
    await check('no snap on a free ratio', state.guide && state.guide.active === null,
      `active=${state.guide && state.guide.active} crop=${state.crop.w}x${state.crop.h}`);
    eHandle.dispatchEvent(cropEvent('pointerup', eX + 10 * cropScale, eY));

    // Shift locks the ratio the drag started with.
    state.crop = { x: 200, y: 200, w: 320, h: 200 }; // 1.6:1
    renderCrop();
    dragHandle(seHandle, toStageX(520), toStageY(400), toStageX(620), toStageY(500), { shiftKey: true });
    const shiftRatio = state.crop.w / state.crop.h;
    await check('shift keeps the starting ratio', Math.abs(shiftRatio - 1.6) < 0.02,
      `${state.crop.w}x${state.crop.h} ratio=${shiftRatio.toFixed(3)}`);

    // Alt inverts the default: the opposite edge stays put.
    state.crop = { x: 200, y: 200, w: 320, h: 200 };
    renderCrop();
    dragHandle(eHandle, toStageX(520), eY, toStageX(620), eY, { altKey: true });
    await check('alt anchors the opposite edge', state.crop.x === 200 && state.crop.w === 420,
      `x=${state.crop.x} w=${state.crop.w}`);

    // Overlay: source and destination boxes, dragged independently, and the out-of-bounds fill.
    state.crop = { x: 0, y: -100, w: 404, h: 820 };
    state.overlay = defaultOverlay();
    state.overlay.enabled = true;
    state.background = 'black';
    ui.overlay.checked = true;
    ui.blur.checked = false;
    renderAll();
    await check('overlay boxes appear',
      overlaySrcBox.hidden === false && overlayDstBox.hidden === false,
      `src=${overlaySrcBox.hidden} dst=${overlayDstBox.hidden}`);
    await check('overlay copy is drawn in the preview',
      overlayPreview.hidden === false && overlayPreview.width > 0 && overlayPreview.height > 0,
      `hidden=${overlayPreview.hidden} ${overlayPreview.width}x${overlayPreview.height}`);
    await check('black fill covers the margin', canvasFill.hidden === false, `hidden=${canvasFill.hidden}`);
    await check('canvas leaves the picture', fittedRect().scale < cropScale,
      `${fittedRect().scale.toFixed(4)} vs ${cropScale.toFixed(4)}`);

    const overlayFit = fittedRect();
    const overlayEvent = (type, clientX, clientY) => new PointerEvent(type, {
      button: 0, buttons: type === 'pointerup' ? 0 : 1,
      clientX, clientY, bubbles: true, cancelable: true, pointerId: 3,
    });
    const sourceBefore = { ...state.overlay.source };
    const sourceCentreX = overlayFit.x + (sourceBefore.x + sourceBefore.w / 2) * overlayFit.scale;
    const sourceCentreY = overlayFit.y + (sourceBefore.y + sourceBefore.h / 2) * overlayFit.scale;
    overlaySrcBox.dispatchEvent(overlayEvent('pointerdown', sourceCentreX, sourceCentreY));
    overlaySrcBox.dispatchEvent(overlayEvent('pointermove', sourceCentreX + 40 * overlayFit.scale, sourceCentreY));
    overlaySrcBox.dispatchEvent(overlayEvent('pointerup', sourceCentreX + 40 * overlayFit.scale, sourceCentreY));
    await check('overlay source drags freely',
      Math.abs(state.overlay.source.x - (sourceBefore.x + 40)) <= 2,
      `${sourceBefore.x} -> ${state.overlay.source.x}`);

    const destBefore = { ...state.overlay.dest };
    const se = overlayDstBox.querySelector('.handle[data-h="se"]');
    const destFit = fittedRect();
    const destSEX = destFit.x + (state.crop.x + destBefore.x + destBefore.w) * destFit.scale;
    const destSEY = destFit.y + (state.crop.y + destBefore.y + destBefore.h) * destFit.scale;
    se.dispatchEvent(overlayEvent('pointerdown', destSEX, destSEY));
    se.dispatchEvent(overlayEvent('pointermove', destSEX + 30 * destFit.scale, destSEY + 20 * destFit.scale));
    se.dispatchEvent(overlayEvent('pointerup', destSEX + 30 * destFit.scale, destSEY + 20 * destFit.scale));
    await check('overlay destination resizes freely',
      state.overlay.dest.w >= destBefore.w + 28 && state.overlay.dest.h >= destBefore.h + 18,
      `${destBefore.w}x${destBefore.h} -> ${state.overlay.dest.w}x${state.overlay.dest.h}`);

    state.background = 'blur';
    ui.blur.checked = true;
    renderCrop();
    await check('blur fill replaces black',
      videoBlur.hidden === false && canvasFill.hidden === true,
      `blur=${videoBlur.hidden} black=${canvasFill.hidden}`);

    state.overlay.enabled = false;
    state.background = 'black';
    state.crop = defaultCrop({ w: media.displayWidth, h: media.displayHeight });
    ui.overlay.checked = false;
    ui.blur.checked = false;
    renderAll();
    await check('overlay boxes hide when off',
      overlaySrcBox.hidden === true && overlayDstBox.hidden === true);

    // Caption band: visible while burning, above the crop box, and draggable.
    state.crop = { x: 0, y: 0, w: 320, h: 320 };
    ui.subtitleMode.value = 'burn';
    // The ASS from the transcription above is still on disk; point the area at it again.
    const assPath = `${clip.replace(/\.[^.]+$/, '')}_clip.ass`;
    // A previous run may have left the fixture; when it did not, a minimal ASS still exercises
    // the preview and the drag math without depending on a transcription.
    const fallbackAss = [
      '[Script Info]',
      'ScriptType: v4.00+',
      'PlayResX: 320',
      'PlayResY: 320',
      '',
      '[V4+ Styles]',
      'Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding',
      'Style: ClipCrop,Arial,20,&H00FFFFFF,&H00FFFFFF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,2,0,5,26,26,0,1',
      '',
      '[Events]',
      'Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text',
      'Dialogue: 0,0:00:00.00,0:00:01.00,ClipCrop,,0,0,0,,{\\pos(160,160)\\fad(100,100)}teste',
    ].join('\n');
    let assText = fallbackAss;
    try { assText = await invoke('read_text', { path: assPath }); } catch { /* fixture absent */ }
    state.areas[0].subtitles = {
      srt: `${clip.replace(/\.[^.]+$/, '')}_clip.srt`,
      ass: assPath,
      assText,
      start: 0,
      end: media.duration,
      language: 'pt',
      words: 6,
    };
    renderCrop();
    await check('caption band shows while burning', captionZone.hidden === false,
      `hidden=${captionZone.hidden}`);
    const zoneZ = Number(getComputedStyle(captionZone).zIndex) || 0;
    const cropZ = Number(getComputedStyle(cropbox).zIndex) || 0;
    await check('caption band sits above the crop box', zoneZ > cropZ,
      `caption=${zoneZ} crop=${cropZ}`);

    const zoneRect = { left: 0, top: 0, right: 800, bottom: 450, width: 800, height: 450, x: 0, y: 0 };
    const realZoneRect = stage.getBoundingClientRect.bind(stage);
    stage.getBoundingClientRect = () => zoneRect;
    renderCrop();
    const zoneFit = fittedRect();
    const zoneScale = zoneFit.scale;
    const zoneX = zoneFit.x;
    const zoneY = zoneFit.y;
    const zoneEvent = (type, videoY) => captionZone.dispatchEvent(new PointerEvent(type, {
      button: 0,
      buttons: type === 'pointerup' ? 0 : 1,
      clientX: zoneX + 160 * zoneScale,
      clientY: zoneY + videoY * zoneScale,
      bubbles: true,
      cancelable: true,
      pointerId: 1,
    }));
    const captionAnchorBefore = captionAnchor();
    zoneEvent('pointerdown', 320 * captionAnchorBefore);
    zoneEvent('pointermove', 320 * 0.2);
    zoneEvent('pointerup', 320 * 0.2);
    await check('dragging the caption band moves the anchor',
      Math.abs(state.captionY - 0.2) < 0.03, `captionY=${state.captionY}`);
    await new Promise((r) => setTimeout(r, 400));
    let movedAss = null;
    try { movedAss = await invoke('read_text', { path: state.areas[0].subtitles.ass }); } catch { /* no fixture */ }
    if (movedAss) {
      const resY = Number((movedAss.match(/PlayResY:\s*(\d+)/) || [])[1]);
      const movedPos = movedAss.match(/\\pos\((-?\d+),(-?\d+)\)/);
      await check('the ASS file follows the caption band',
        !!movedPos && resY > 0
          && Math.abs(Number(movedPos[2]) - Math.round(resY * 0.2)) <= 2,
        movedAss.split('\n').find((line) => line.includes('\\pos(')) || 'no pos line');
    } else {
      await report('info caption ASS fixture missing, skipped file rewrite check');
    }
    stage.getBoundingClientRect = realZoneRect;

    ui.subtitleMode.value = 'none';
    renderCrop();
    await check('caption band hides with no subtitles', captionZone.hidden === true,
      `hidden=${captionZone.hidden}`);
    ui.subtitleMode.value = 'burn';
    state.crop = defaultCrop({ w: media.displayWidth, h: media.displayHeight });
    renderCrop();

    stage.getBoundingClientRect = realStageRect;
    state.crop = defaultCrop({ w: media.displayWidth, h: media.displayHeight });
    renderCrop();
    renderFields();

    // In/out are thin lines like the playhead, not blocks.
    await check('trim markers are lines',
      getComputedStyle(inHandle).width === '2px' && getComputedStyle(outHandle).width === '2px',
      `in=${getComputedStyle(inHandle).width} out=${getComputedStyle(outHandle).width}`);

    // The "open a video" hint must be gone once a clip is loaded (regression: a CSS `display`
    // rule used to override the `hidden` attribute).
    await check('hint hidden with media', getComputedStyle(ui.hint).display === 'none',
      `display=${getComputedStyle(ui.hint).display}`);
    await check('crop overlay visible', getComputedStyle(cropbox).display !== 'none',
      `display=${getComputedStyle(cropbox).display}`);
    await check('timeline visible', getComputedStyle(timeline).display !== 'none',
      `display=${getComputedStyle(timeline).display}`);

    // Settings is a centred dialog, not a popover clipped by the toolbar's overflow.
    await check('settings starts closed', ui.settingsOverlay.hidden === true);
    ui.settings.click();
    const dialogRect = ui.settingsMenu.getBoundingClientRect();
    const centreX = (dialogRect.left + dialogRect.right) / 2;
    const centreY = (dialogRect.top + dialogRect.bottom) / 2;
    await check('settings opens centred',
      ui.settingsOverlay.hidden === false
        && dialogRect.width > 200
        && Math.abs(centreX - window.innerWidth / 2) < 4
        && Math.abs(centreY - window.innerHeight / 2) < 4,
      `rect=${Math.round(dialogRect.left)},${Math.round(dialogRect.top)} `
        + `${Math.round(dialogRect.width)}x${Math.round(dialogRect.height)} `
        + `viewport=${window.innerWidth}x${window.innerHeight}`);
    ui.settingsClose.click();
    await check('settings closes', ui.settingsOverlay.hidden === true);

    // Exports: MP4 (all audio tracks preserved) and GIF. One listener feeds a queue so both runs
    // can be awaited without racing the event.
    const doneQueue = [];
    await tauri.event.listen('export-done', (event) => doneQueue.push(event.payload));
    const waitDone = async () => {
      const deadline = Date.now() + 90000;
      while (Date.now() < deadline) {
        if (doneQueue.length) return doneQueue.shift();
        await new Promise((r) => setTimeout(r, 50));
      }
      return null;
    };

    const payload = {
      source: clip,
      startSeconds: 0,
      endSeconds: Math.min(1, media.duration),
      crop: { x: 0, y: 0, w: media.displayWidth, h: media.displayHeight },
      displayWidth: media.displayWidth,
      displayHeight: media.displayHeight,
      rotation: media.rotation,
      audioStreams: media.audioStreams || [],
      primaryAudio: (media.audioStreams && media.audioStreams.length > 1)
        ? media.audioStreams[media.audioStreams.length - 1].index
        : null,
      segments: [],
    };

    await invoke('start_export', { payload: { ...payload, format: 'mp4' } });
    const mp4 = await waitDone();
    await check('export mp4', !!(mp4 && mp4.ok), mp4 ? (mp4.path || mp4.error) : 'timeout');

    if (mp4 && mp4.ok) {
      const out = await invoke('probe', { path: mp4.path });
      await check('mp4 video', out.videoCodec === 'h264', out.videoCodec);
      await check(
        'mp4 audio tracks kept',
        out.audioStreams.length === (media.audioStreams || []).length,
        `${out.audioStreams.length}/${(media.audioStreams || []).length}`,
      );
      if ((media.audioStreams || []).length > 0) {
        await check('mp4 audio codec', out.audioStreams.every((s) => s.codec === 'aac'),
          out.audioStreams.map((s) => s.codec).join(','));
      }
    }

    // The new composition path: crop leaving the picture, blurred margin and a copied overlay.
    const composedCrop = { x: 0, y: -100, w: 404, h: 820 };
    await invoke('start_export', {
      payload: {
        ...payload,
        endSeconds: Math.min(0.6, media.duration),
        crop: composedCrop,
        segments: [],
        overlay: { source: { x: 0, y: 0, w: 200, h: 200 }, dest: { x: 60, y: 60, w: 160, h: 160 } },
        background: 'blur',
        format: 'mp4',
      },
    });
    const composed = await waitDone();
    await check('export with canvas and overlay', !!(composed && composed.ok),
      composed ? (composed.path || composed.error) : 'timeout');
    if (composed && composed.ok) {
      const out = await invoke('probe', { path: composed.path });
      await check('composed export keeps the canvas size',
        out.displayWidth === composedCrop.w && out.displayHeight === composedCrop.h,
        `${out.displayWidth}x${out.displayHeight}`);
    }

    // Two areas of 0.6 s each must come out as one 1.2 s clip.
    const half = Math.min(0.6, media.duration / 3);
    await invoke('start_export', {
      payload: {
        ...payload,
        segments: [
          { startSeconds: 0, endSeconds: half, crop: { x: 0, y: 0, w: 540, h: 960 } },
          { startSeconds: half + 0.2, endSeconds: half * 2 + 0.2, crop: { x: 540, y: 0, w: 540, h: 960 } },
        ],
        format: 'mp4',
      },
    });
    const joined = await waitDone();
    await check('export joins several areas', !!(joined && joined.ok),
      joined ? (joined.path || joined.error) : 'timeout');
    if (joined && joined.ok) {
      const info = await invoke('probe', { path: joined.path });
      await check('joined duration is the sum',
        Math.abs(info.duration - half * 2) < 0.3,
        `${info.duration.toFixed(3)}s expected ${(half * 2).toFixed(3)}s`);
      await check('joined size comes from the first area',
        info.displayWidth === 540 && info.displayHeight === 960,
        `${info.displayWidth}x${info.displayHeight}`);
    }

    await invoke('start_export', { payload: { ...payload, format: 'gif' } });
    const gif = await waitDone();
    await check('export gif', !!(gif && gif.ok), gif ? (gif.path || gif.error) : 'timeout');

    // Transcription, when faster-whisper is configured on this machine.
    if (state.whisper && state.whisper.available) {
      try {
        // Two areas, with the second one active: Transcrever must caption both.
        state.areas = [
          {
            id: 1,
            crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
            trimIn: 0,
            trimOut: Math.min(2, media.duration / 2),
            subtitles: null,
          },
          {
            id: 2,
            crop: {
              x: Math.max(0, media.displayWidth - 540),
              y: 0,
              w: 540,
              h: Math.min(960, media.displayHeight),
            },
            trimIn: Math.min(3, media.duration - 2),
            trimOut: Math.min(5, media.duration),
            subtitles: null,
          },
        ];
        state.active = 1;
        renderAll();
        stopPlayback();
        await transcribe();
        stopPlayback();
        await check('transcribe captions every area',
          state.areas.every((area) => area.subtitles && area.subtitles.words > 0),
          state.areas
            .map((area, i) => `area${i + 1}=${area.subtitles ? `${area.subtitles.words}w` : 'none'}`)
            .join(' '));
        await check('each area gets its own subtitle file',
          state.areas[0].subtitles.srt !== state.areas[1].subtitles.srt,
          `${state.areas[0].subtitles.srt} vs ${state.areas[1].subtitles.srt}`);

        // The preview must draw the caption where the export will burn it.
        state.active = 0;
        ui.subtitleMode.value = 'burn';
        state.playhead = 0.5;
        renderAll();
        await check('caption preview is visible while burning',
          subtitlePreview.hidden === false && subtitlePreview.textContent.length > 0,
          `hidden=${subtitlePreview.hidden} text="${subtitlePreview.textContent}"`);

        // The preview follows the playhead, not the active area.
        state.active = 0;
        state.playhead = state.areas[1].trimIn + 0.5;
        renderAll();
        await check('caption preview follows the playhead into another area',
          subtitlePreview.hidden === false && subtitlePreview.textContent.length > 0,
          `hidden=${subtitlePreview.hidden} text="${subtitlePreview.textContent}"`);
        state.playhead = 0.5;
        renderAll();

        ui.subtitleMode.value = 'none';
        renderAll();
        await check('caption preview hides with no subtitles',
          subtitlePreview.hidden === true, `hidden=${subtitlePreview.hidden}`);
        ui.subtitleMode.value = 'burn';

        // The real Save path: both areas with burned captions joined into one file. The first crop
        // also leaves the picture, with a blurred margin and an overlay, so this is the whole
        // composition stack in one real export.
        state.areas[0].crop = { x: 0, y: -60, w: 540, h: 1020 };
        state.overlay = defaultOverlay();
        state.overlay.enabled = true;
        state.background = 'blur';
        renderAll();
        const expectedTotal = state.areas.reduce(
          (sum, area) => sum + (area.trimOut - area.trimIn),
          0,
        );
        await save('mp4');
        const saved = await waitDone();
        await check('save() joins the areas with captions', !!(saved && saved.ok),
          saved ? (saved.path || saved.error) : 'timeout');
        if (saved && saved.ok) {
          const info = await invoke('probe', { path: saved.path });
          await check('save() duration is the sum',
            Math.abs(info.duration - expectedTotal) < 0.4,
            `${info.duration.toFixed(3)}s expected ${expectedTotal.toFixed(3)}s`);
        }
        stopPlayback();

        // Project persistence: the sidecar must bring back areas, crops and captions.
        state.projectReady = true;
        state.overlay = defaultOverlay();
        state.overlay.enabled = true;
        state.overlay.source = { x: 10, y: 10, w: 100, h: 100 };
        state.overlay.dest = { x: 20, y: 20, w: 120, h: 80 };
        state.background = 'blur';
        saveProjectNow();
        await state.projectWrite;
        const projectPath = state.projectPath;
        await check('project file is written beside the video',
          !!projectPath && projectPath === `${clip}.clipcrop.json`, projectPath);

        const before = state.areas.map((area) => ({
          crop: { ...area.crop },
          trimIn: area.trimIn,
          trimOut: area.trimOut,
        }));
        state.areas = [{
          id: 1,
          crop: defaultCrop({ w: media.displayWidth, h: media.displayHeight }),
          trimIn: 0,
          trimOut: media.duration,
          subtitles: null,
        }];
        state.active = 0;
        state.overlay = null;
        state.background = 'black';
        ui.subtitleMode.value = 'none';
        const restored = await restoreProject(media);
        await check('project restores areas, crops and captions',
          restored
            && state.areas.length === before.length
            && state.areas[0].crop.w === before[0].crop.w
            && state.areas[1].crop.w === before[1].crop.w
            && Math.abs(state.areas[1].trimIn - before[1].trimIn) < 0.01
            && state.areas.every((area) => area.subtitles && area.subtitles.assText.length > 0),
          `restored=${restored} areas=${state.areas.length} `
            + `crop2=${state.areas[1] && state.areas[1].crop.w} `
            + `subs=${state.areas.map((area) => (area.subtitles ? 'y' : 'n')).join('')}`);
        await check('project restores overlay and background',
          !!state.overlay && state.overlay.enabled
            && state.overlay.source.w === 100 && state.overlay.dest.w === 120
            && state.background === 'blur',
          `overlay=${state.overlay ? `${state.overlay.source.w}x${state.overlay.source.h}` : 'none'} `
            + `enabled=${state.overlay && state.overlay.enabled} bg=${state.background}`);
        await invoke('delete_project', { source: clip });
      } catch (err) {
        await check('transcribe', false, String(err));
      }
    } else {
      await report('info whisper not configured, skipping transcription');
    }

    // Opening a clip starts playback by itself. The opening overlay has to show the instant an
    // open starts, and be gone once the first frame is decoded.
    stopPlayback();
    const pendingOpen = openPath(clip);
    await check('opening indicator appears while the file opens',
      !ui.opening.hidden && ui.openingPhase.textContent.length > 0
        && ui.openingName.textContent.length > 0,
      `hidden=${ui.opening.hidden} phase=${ui.openingPhase.textContent} `
        + `name=${ui.openingName.textContent}`);
    await pendingOpen;
    await new Promise((r) => setTimeout(r, 400));
    await check('opening indicator clears after the first frame',
      ui.opening.hidden === true,
      `hidden=${ui.opening.hidden}`);
    await check('opening a clip starts playback',
      state.playing && !video.paused,
      `playing=${state.playing} paused=${video.paused} t=${video.currentTime.toFixed(2)}`);
    stopPlayback();
  } catch (err) {
    failed = true;
    await report(`FAIL media ${err}`);
  }

  await invoke('uitest_done', { failed });
}

boot();
