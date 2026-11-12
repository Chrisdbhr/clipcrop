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
  subtitles: null,      // { srt, ass, language, start, end }
  crop: { x: 0, y: 0, w: 16, h: 16 },
  trimIn: 0,
  trimOut: 0,
  aspectLock: false,
  busy: false,
  playing: false,
  drag: null,           // { kind, handle, startCrop, originX, originY, startTrim }
  guide: null,          // { rect, handle, alt, active } while resizing the crop
  lastCropPointer: null, // last pointer position during a crop drag, for modifier changes
  pendingBefore: null,  // snapshot taken when a drag starts, committed on release
  playhead: 0,          // authoritative playhead for drawing, ahead of a pending seek
  lastSeek: 0,
  seekTimer: 0,
};

// ------------------------------------------------------------------ dom

const el = (id) => document.getElementById(id);
const video = el('video');
const stage = el('stage');
const cropbox = el('cropbox');
const cropLabel = el('cropLabel');
const timeline = el('timeline');
const track = el('track');
const selection = el('selection');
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
  shell: el('btnShell'),
  save: el('btnSave'),
  saveGif: el('btnSaveGif'),
  transcribe: el('btnTranscribe'),
  subtitleMode: el('subtitleMode'),
  cancel: el('btnCancel'),
  encoder: el('encoder'),
  aspect: el('chkAspect'),
  copyAudio: el('chkCopyAudio'),
  txtIn: el('txtIn'),
  txtOut: el('txtOut'),
  txtX: el('txtX'),
  txtY: el('txtY'),
  txtW: el('txtW'),
  txtH: el('txtH'),
  duration: el('lblDuration'),
  output: el('lblOutput'),
  progressWrap: el('progressWrap'),
  progress: el('progress'),
  hint: el('hint'),
};

// ------------------------------------------------------------------ geometry (mirrors crop_math)

const evenDown = (v) => (v <= 0 ? 0 : Math.floor(v / 2) * 2);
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

function fullFrame(frame) {
  return clampCrop({ x: 0, y: 0, w: frame.w, h: frame.h }, frame);
}

function isFullFrame(crop, frame) {
  return crop.x === 0 && crop.y === 0 && crop.w === evenDown(frame.w) && crop.h === evenDown(frame.h);
}

function withAspect(r, frame, aspect, anchor) {
  if (!(aspect > 0)) return clampCrop(r, frame);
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
  return clampCrop({ x, y, w, h }, frame);
}

/** Applies an aspect ratio keeping the rectangle's centre fixed (Alt-drag). */
function withAspectCentered(r, frame, aspect) {
  if (!(aspect > 0)) return clampCrop(r, frame);
  let w = r.w;
  let h = r.h;
  if (w / Math.max(1, h) >= aspect) h = Math.max(MIN_CROP, Math.round(w / aspect));
  else w = Math.max(MIN_CROP, Math.round(h * aspect));
  w = evenUp(w);
  h = evenUp(h);

  const centreX = r.x + r.w / 2;
  const centreY = r.y + r.h / 2;
  return clampCrop(
    { x: Math.round(centreX - w / 2), y: Math.round(centreY - h / 2), w, h },
    frame,
  );
}

function resizeCrop(start, frame, handle, dx, dy, aspect, alt = false) {
  let left = start.x, top = start.y;
  let right = start.x + start.w, bottom = start.y + start.h;

  // Alt grows the rectangle from its centre: the opposite edge moves by the same amount.
  if (handle.includes('w')) { left += dx; if (alt) right -= dx; }
  if (handle.includes('e')) { right += dx; if (alt) left -= dx; }
  if (handle.includes('n')) { top += dy; if (alt) bottom -= dy; }
  if (handle.includes('s')) { bottom += dy; if (alt) top -= dy; }

  if (right - left < MIN_CROP) {
    if (alt) {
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
    if (alt) {
      const centre = (top + bottom) / 2;
      top = Math.round(centre - MIN_CROP / 2);
      bottom = top + MIN_CROP;
    } else if (handle.includes('n')) {
      top = bottom - MIN_CROP;
    } else {
      bottom = top + MIN_CROP;
    }
  }

  const r = clampCrop({ x: left, y: top, w: right - left, h: bottom - top }, frame);
  if (!(aspect > 0)) return r;
  return alt ? withAspectCentered(r, frame, aspect) : withAspect(r, frame, aspect, handle);
}

function moveCrop(start, frame, dx, dy) {
  return clampCrop({ x: start.x + dx, y: start.y + dy, w: start.w, h: start.h }, frame);
}

function outputSize(crop) {
  return { w: Math.max(2, evenDown(crop.w)), h: Math.max(2, evenDown(crop.h)) };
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
    crop: { ...state.crop },
    trimIn: state.trimIn,
    trimOut: state.trimOut,
    playhead: state.playhead,
  };
}

function sameSnapshot(a, b) {
  return a.trimIn === b.trimIn
    && a.trimOut === b.trimOut
    && a.playhead === b.playhead
    && a.crop.x === b.crop.x
    && a.crop.y === b.crop.y
    && a.crop.w === b.crop.w
    && a.crop.h === b.crop.h;
}

function record(before) {
  if (!before || sameSnapshot(before, snapshot())) return;
  history.undo.push(before);
  if (history.undo.length > HISTORY_LIMIT) history.undo.shift();
  history.redo.length = 0;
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
  state.crop = { ...s.crop };
  state.trimIn = s.trimIn;
  state.trimOut = s.trimOut;
  state.playhead = s.playhead;
  state.guide = null;
  renderGuides();
  renderAll();
  requestSeek(state.playhead);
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

// ------------------------------------------------------------------ layout

/** The rect the video actually occupies inside the stage (object-fit: contain). */
function fittedRect() {
  const box = stage.getBoundingClientRect();
  if (!state.media) return { x: 0, y: 0, w: box.width, h: box.height, scale: 1 };
  const vw = state.media.displayWidth;
  const vh = state.media.displayHeight;
  if (vw <= 0 || vh <= 0) return { x: 0, y: 0, w: box.width, h: box.height, scale: 1 };
  const scale = Math.min(box.width / vw, box.height / vh);
  const w = vw * scale;
  const h = vh * scale;
  return { x: (box.width - w) / 2, y: (box.height - h) / 2, w, h, scale };
}

function renderCrop() {
  if (!state.media) {
    cropbox.hidden = true;
    return;
  }
  const fit = fittedRect();
  cropbox.hidden = false;
  cropbox.style.left = `${fit.x + state.crop.x * fit.scale}px`;
  cropbox.style.top = `${fit.y + state.crop.y * fit.scale}px`;
  cropbox.style.width = `${Math.max(1, state.crop.w * fit.scale)}px`;
  cropbox.style.height = `${Math.max(1, state.crop.h * fit.scale)}px`;

  const ratio = state.guide && state.guide.active ? `${state.guide.active} · ` : '';
  cropLabel.textContent = `${ratio}${state.crop.w}×${state.crop.h} @ ${state.crop.x},${state.crop.y}`;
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

    // Alt drags grow from the centre, so the ghosts must too.
    const rect = guide.alt
      ? withAspectCentered(guide.rect, frame, ratio.value)
      : withAspect(guide.rect, frame, ratio.value, guide.handle);
    element.style.left = `${fit.x + rect.x * fit.scale}px`;
    element.style.top = `${fit.y + rect.y * fit.scale}px`;
    element.style.width = `${Math.max(1, rect.w * fit.scale)}px`;
    element.style.height = `${Math.max(1, rect.h * fit.scale)}px`;
    element.classList.toggle('active', guide.active === name);
  }
}

function renderTimeline() {
  if (!state.media) {
    timeline.hidden = true;
    return;
  }
  timeline.hidden = false;
  const d = duration();
  const width = track.clientWidth;
  const toPx = (t) => (d > 0 ? (t / d) * width : 0);

  const inX = toPx(state.trimIn);
  const outX = toPx(state.trimOut);
  selection.style.left = `${10 + inX}px`;
  selection.style.width = `${Math.max(1, outX - inX)}px`;
  inHandle.style.left = `${10 + inX}px`;
  outHandle.style.left = `${10 + outX}px`;
  playhead.style.left = `${10 + toPx(state.playhead)}px`;
}

function renderFields() {
  const crop = state.crop;
  ui.txtIn.value = formatTime(state.trimIn);
  ui.txtOut.value = formatTime(state.trimOut);
  ui.duration.textContent = formatTime(Math.max(0, state.trimOut - state.trimIn));

  if (document.activeElement !== ui.txtX) ui.txtX.value = crop.x;
  if (document.activeElement !== ui.txtY) ui.txtY.value = crop.y;
  if (document.activeElement !== ui.txtW) ui.txtW.value = crop.w;
  if (document.activeElement !== ui.txtH) ui.txtH.value = crop.h;

  const out = outputSize(crop);
  ui.output.textContent = `${out.w}×${out.h}`;
}

function renderAll() {
  renderCrop();
  renderTimeline();
  renderFields();
  const has = !!state.media;
  for (const b of [ui.play, ui.prev, ui.next, ui.reset, ui.save, ui.saveGif]) b.disabled = !has || state.busy;
  ui.transcribe.disabled = !has || state.busy || !(state.whisper && state.whisper.available);
  ui.cancel.hidden = !state.busy;
  ui.play.textContent = state.playing ? '⏹ Parar' : '▶ Play';
  ui.play.classList.toggle('active', state.playing);
  hintKeys.textContent = has
    ? 'Clique esquerdo marca o início · direito marca o fim · Shift+clique move só o cursor · Espaço toca · Ctrl+Z desfaz'
    : '';
  ui.hint.hidden = has;
}

// ------------------------------------------------------------------ open

async function openPath(path) {
  if (!path) return;
  stopPlayback();
  setStatus('Lendo o vídeo…');
  try {
    const media = await invoke('probe', { path });
    state.media = media;
    state.crop = fullFrame({ w: media.displayWidth, h: media.displayHeight });
    state.trimIn = 0;
    state.trimOut = media.duration;
    state.playhead = 0;
    resetHistory();

    video.src = tauri.core.convertFileSrc(path);

    document.title = `ClipCrop — ${path.split(/[\\/]/).pop()}`;
    setStatus(`${media.displayWidth}×${media.displayHeight} · ${media.fps.toFixed(3)} fps · ${formatTime(media.duration)} · ${media.videoCodec}`);
    renderAll();

    // Start playing as soon as the metadata is there. Silent autoplay would look broken, so a
    // refused gesture leaves it paused with a hint instead of muting.
    await waitForMetadata();
    await startPlayback(state.trimIn, false);
  } catch (err) {
    setStatus(`Não foi possível abrir: ${err}`, true);
    console.error(err);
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
 * Starts playback from `from` and stops at the selection end.
 *
 * `mutedFallback` is for actions the user just triggered: if the browser refuses audible playback
 * the picture still moves. Automatic playback passes false, because silent autoplay looks broken.
 */
async function startPlayback(from, mutedFallback = true) {
  if (!state.media) return;
  if (state.trimOut - state.trimIn < 0.05) {
    setStatus('Seleção curta demais para tocar.', true);
    return;
  }

  // Jump and play without awaiting anything in between: the browser only allows audible playback
  // while the user gesture is still fresh.
  cancelPendingSeek();
  const start = clampTime(from);
  state.playhead = start;
  video.currentTime = start;
  state.playing = true;
  renderAll();
  setStatus('Tocando seleção…');

  try {
    await video.play();
  } catch (err) {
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
      setStatus(`Não foi possível tocar: ${err}`, true);
      return;
    }
  }
  tickPlayback();
}

async function togglePlayback() {
  if (!state.media) return;
  if (state.playing) {
    stopPlayback();
    return;
  }
  await startPlayback(state.trimIn);
}

function tickPlayback() {
  if (!state.playing) return;
  renderTimeline();
  if (video.currentTime >= state.trimOut - 1e-3) {
    video.pause();
    state.playing = false;
    video.currentTime = state.trimOut;
    setStatus('Parado.');
    renderAll();
    return;
  }
  requestAnimationFrame(tickPlayback);
}

function stopPlayback() {
  if (!state.playing) return;
  state.playing = false;
  video.pause();
  renderAll();
}

// ------------------------------------------------------------------ crop dragging

function onCropPointerDown(event) {
  if (!state.media || event.button !== 0) return;
  const handle = event.target.dataset ? event.target.dataset.h : null;
  const fit = fittedRect();
  const rect = stage.getBoundingClientRect();
  const localX = event.clientX - rect.left;
  const localY = event.clientY - rect.top;

  beginEdit();
  state.drag = {
    kind: 'crop',
    handle: handle || 'move',
    startCrop: { ...state.crop },
    originX: localX,
    originY: localY,
    scale: fit.scale || 1,
  };
  cropbox.setPointerCapture(event.pointerId);
  event.preventDefault();
  event.stopPropagation();
}

/**
 * Applies one crop drag step. `shift` locks the ratio the drag started with; `alt` grows the
 * rectangle from its centre (Photoshop-style).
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
    const moved = moveCrop(drag.startCrop, frame, dx, dy);
    state.guide = null;
    renderGuides();
    if (moved.x !== state.crop.x || moved.y !== state.crop.y) {
      state.crop = moved;
      renderCrop();
      renderFields();
    }
    return;
  }

  // Shift (or the checkbox) locks the ratio the drag started with.
  const lockAspect = state.aspectLock || shift;
  const aspect = lockAspect && drag.startCrop.h > 0
    ? drag.startCrop.w / drag.startCrop.h
    : null;

  const next = resizeCrop(drag.startCrop, frame, drag.handle, dx, dy, aspect, alt);

  // Snap to the nearest offered ratio, unless a ratio is already locked.
  let snapped = next;
  let active = null;
  if (!lockAspect) {
    const rawAspect = next.w / next.h;
    let best = null;
    for (const ratio of RATIOS) {
      const delta = Math.abs(rawAspect - ratio.value) / ratio.value;
      if (delta <= SNAP_TOLERANCE && (!best || delta < best.delta)) best = { ratio, delta };
    }
    if (best) {
      snapped = alt
        ? withAspectCentered(next, frame, best.ratio.value)
        : withAspect(next, frame, best.ratio.value, drag.handle);
      active = best.ratio.name;
    }
  }

  state.guide = { rect: next, handle: drag.handle, alt, active };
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
    renderGuides();
    renderCrop();
    endEdit();
    try { cropbox.releasePointerCapture(event.pointerId); } catch { /* already released */ }
  }
}

// ------------------------------------------------------------------ timeline dragging

function timelineTimeAt(clientX) {
  const rect = track.getBoundingClientRect();
  const width = rect.width || 1;
  const fraction = Math.min(Math.max((clientX - rect.left) / width, 0), 1);
  return duration() * fraction;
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

function onTimelinePointerDown(event) {
  if (!state.media) return;
  stopPlayback();
  event.preventDefault();

  const rect = track.getBoundingClientRect();
  const width = rect.width || 1;
  const inX = rect.left + (duration() > 0 ? (state.trimIn / duration()) * width : 0);
  const outX = rect.left + (duration() > 0 ? (state.trimOut / duration()) * width : 0);
  const dIn = Math.abs(event.clientX - inX);
  const dOut = Math.abs(event.clientX - outX);
  const t = snapToFrame(timelineTimeAt(event.clientX));

  // Grabbing a handle always drags that handle, whichever button started it.
  let kind = null;
  if (dIn <= 8 && dIn <= dOut) kind = 'trimIn';
  else if (dOut <= 8) kind = 'trimOut';

  if (!kind) {
    if (event.button === 2) {
      kind = 'trimOut';           // right click: end of the selection
    } else if (event.button === 1 || (event.button === 0 && event.shiftKey)) {
      kind = 'scrub';             // middle click / Shift+left: move the playhead only
    } else if (event.button === 0) {
      kind = 'trimIn';            // left click: start of the selection
    } else {
      return;
    }
  }

  state.drag = { kind };
  try { timeline.setPointerCapture(event.pointerId); } catch { /* synthetic event */ }

  beginEdit();
  if (kind === 'scrub') requestSeek(t);
  else applyTrim(kind, t);
}

function onTimelinePointerMove(event) {
  const drag = state.drag;
  if (!drag || drag.kind === 'crop') return;
  const t = snapToFrame(timelineTimeAt(event.clientX));

  if (drag.kind === 'scrub') requestSeek(t);
  else applyTrim(drag.kind, t);
}

function onTimelinePointerUp(event) {
  const kind = state.drag && state.drag.kind;
  if (kind && kind !== 'crop') {
    state.drag = null;
    try { timeline.releasePointerCapture(event.pointerId); } catch { /* already released */ }
    endEdit();
    renderFields();

    // Releasing the in/out marker plays what it just marked: from the new start, or the last
    // couple of seconds before the new end, so the cut frame is seen and heard.
    if (kind === 'trimIn') {
      startPlayback(state.trimIn);
    } else if (kind === 'trimOut') {
      const tail = Math.max(state.trimIn, state.trimOut - 2);
      startPlayback(tail);
    }
  }
}

// ------------------------------------------------------------------ actions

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
    state.crop = fullFrame({ w: state.media.displayWidth, h: state.media.displayHeight });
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
  if (state.trimOut - state.trimIn <= 0.05) {
    setStatus('Seleção curta demais para transcrever.', true);
    return;
  }

  stopPlayback();
  const out = outputSize(state.crop);
  state.busy = true;
  renderAll();
  setStatus(`Transcrevendo com ${state.whisper.model}… isso pode levar um tempo.`);

  try {
    const result = await invoke('transcribe', {
      path: state.media.path,
      start: state.trimIn,
      end: state.trimOut,
      outputWidth: out.w,
      outputHeight: out.h,
    });
    state.subtitles = {
      ...result,
      start: state.trimIn,
      end: state.trimOut,
    };
    ui.subtitleMode.value = 'burn';
    setStatus(
      `${result.words} palavras (${result.language}) · legenda em ${result.srt}`,
    );
  } catch (err) {
    state.subtitles = null;
    setStatus(`Transcrição falhou: ${err}`, true);
  } finally {
    state.busy = false;
    renderAll();
  }
}

async function toggleShell() {
  try {
    const installed = await invoke('shell_installed');
    const message = await invoke('set_shell', { enabled: !installed });
    setStatus(message);
  } catch (err) {
    setStatus(`Registro do Windows: ${err}`, true);
  }
}

async function save(format = 'mp4') {
  if (!state.media || state.busy) return;
  if (state.trimOut - state.trimIn <= 1e-6) {
    setStatus('Seleção vazia: ajuste o início e o fim.', true);
    return;
  }
  stopPlayback();

  const mode = ui.subtitleMode.value;
  if (mode !== 'none' && !state.subtitles) {
    setStatus('Legenda escolhida mas nada transcrito ainda. Clique em Transcrever.', true);
    return;
  }
  const subtitleFile = mode === 'embed'
    ? (state.subtitles && state.subtitles.srt)
    : mode === 'burn'
      ? (state.subtitles && state.subtitles.ass)
      : null;
  const subtitleLanguage = state.subtitles ? state.subtitles.language : '';

  state.busy = true;
  ui.progressWrap.hidden = false;
  ui.progress.style.width = '0%';
  setStatus(format === 'gif' ? 'Gerando GIF… 0%' : 'Codificando… 0%');
  renderAll();

  try {
    await invoke('start_export', {
      payload: {
        source: state.media.path,
        startSeconds: state.trimIn,
        endSeconds: state.trimOut,
        crop: state.crop,
        displayWidth: state.media.displayWidth,
        displayHeight: state.media.displayHeight,
        rotation: state.media.rotation,
        // All tracks travel to Rust; none is dropped on the way.
        audioStreams: state.media.audioStreams || [],
        copyAudio: ui.copyAudio.checked,
        format,
        subtitleMode: format === 'gif' ? 'none' : mode,
        subtitleFile,
        subtitleLanguage,
      },
    });
  } catch (err) {
    state.busy = false;
    ui.progressWrap.hidden = true;
    setStatus(`Exportação: ${err}`, true);
    renderAll();
  }
}

function applyCropFields() {
  if (!state.media) return;
  const frame = { w: state.media.displayWidth, h: state.media.displayHeight };
  const x = Number(ui.txtX.value) || 0;
  const y = Number(ui.txtY.value) || 0;
  const w = Number(ui.txtW.value) || 0;
  const h = Number(ui.txtH.value) || 0;
  if (w <= 0 || h <= 0) {
    renderFields();
    return;
  }
  withHistory(() => {
    state.crop = clampCrop({ x, y, w, h }, frame);
  });
  renderCrop();
  renderFields();
}

function applyRangeFields() {
  if (!state.media) return;
  const from = parseTime(ui.txtIn.value);
  const to = parseTime(ui.txtOut.value);
  if (from === null || to === null || to <= from) {
    renderFields();
    return;
  }
  withHistory(() => {
    state.trimIn = clampTime(from);
    state.trimOut = clampTime(to);
  });
  renderTimeline();
  renderFields();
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
  ui.shell.addEventListener('click', toggleShell);
  ui.save.addEventListener('click', () => save('mp4'));
  ui.saveGif.addEventListener('click', () => save('gif'));
  ui.transcribe.addEventListener('click', transcribe);
  ui.cancel.addEventListener('click', async () => {
    setStatus('Cancelando…');
    await invoke('cancel_export');
  });
  ui.aspect.addEventListener('change', () => { state.aspectLock = ui.aspect.checked; });

  for (const input of [ui.txtX, ui.txtY, ui.txtW, ui.txtH]) {
    input.addEventListener('change', applyCropFields);
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { applyCropFields(); input.blur(); } });
  }
  for (const input of [ui.txtIn, ui.txtOut]) {
    input.addEventListener('change', applyRangeFields);
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { applyRangeFields(); input.blur(); } });
  }

  cropbox.addEventListener('pointerdown', onCropPointerDown);
  cropbox.addEventListener('pointermove', onCropPointerMove);
  cropbox.addEventListener('pointerup', onCropPointerUp);
  cropbox.addEventListener('pointercancel', onCropPointerUp);

  timeline.addEventListener('pointerdown', onTimelinePointerDown);
  timeline.addEventListener('pointermove', onTimelinePointerMove);
  timeline.addEventListener('pointerup', onTimelinePointerUp);
  timeline.addEventListener('pointercancel', onTimelinePointerUp);

  video.addEventListener('timeupdate', () => {
    if (!state.playing) return;
    state.playhead = video.currentTime;
    renderTimeline();
  });
  video.addEventListener('seeked', () => {
    if (state.drag && state.drag.kind !== 'crop') return; // a drag owns the playhead
    state.playhead = video.currentTime;
    renderTimeline();
  });
  video.addEventListener('loadedmetadata', renderAll);

  window.addEventListener('resize', () => { renderCrop(); renderTimeline(); });

  document.addEventListener('keydown', (e) => {
    // Modifiers must take effect without waiting for the next mouse move.
    if ((e.key === 'Alt' || e.key === 'Shift') && state.drag && state.drag.kind === 'crop'
      && state.lastCropPointer) {
      e.preventDefault();
      updateCropDrag(state.lastCropPointer.x, state.lastCropPointer.y, e.shiftKey, e.altKey);
      return;
    }

    const tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA') return;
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
      default: break;
    }
  });

  document.addEventListener('keyup', (e) => {
    if ((e.key === 'Alt' || e.key === 'Shift') && state.drag && state.drag.kind === 'crop'
      && state.lastCropPointer) {
      updateCropDrag(state.lastCropPointer.x, state.lastCropPointer.y, e.shiftKey, e.altKey);
    }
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
    setStatus(`Codificando… ${percent.toFixed(0)}%${speed}`);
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
    if (!info.ffmpeg) {
      setStatus('ffmpeg/ffprobe não encontrado no PATH.', true);
    }
    console.log('log:', info.log_path);
  } catch (err) {
    setStatus(`Não foi possível falar com o núcleo: ${err}`, true);
  }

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
  await check('time format', formatTime(61.5) === '01:01.500', formatTime(61.5));
  await check('time parse', parseTime('1:02') === 62 && parseTime('2.5') === 2.5);
  await check('full frame', isFullFrame(fullFrame(frame), frame));
  await check('output size', outputSize({ x: 0, y: 0, w: 1520, h: 880 }).w === 1520);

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
    state.crop = fullFrame({ w: media.displayWidth, h: media.displayHeight });
    state.trimIn = 0;
    state.trimOut = media.duration;
    state.playhead = 0;
    video.src = tauri.core.convertFileSrc(clip);
    renderAll();

    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('metadata timeout')), 15000);
      video.addEventListener('loadedmetadata', () => { clearTimeout(timer); resolve(); }, { once: true });
      video.addEventListener('error', () => { clearTimeout(timer); reject(new Error('video error ' + (video.error && video.error.code))); }, { once: true });
    });
    await check('video metadata', video.videoWidth === media.displayWidth && video.videoHeight === media.displayHeight,
      `${video.videoWidth}x${video.videoHeight}`);
    await check('video duration', Math.abs(video.duration - media.duration) < 0.2, `${video.duration.toFixed(3)}`);

    // Audio must be live by default; the self-test mutes right after for the hidden run.
    await check('audio unmuted by default', video.muted === false && video.volume === 1,
      `muted=${video.muted} volume=${video.volume}`);
    video.muted = true; // never make noise during a hidden check

    await seekTo(Math.min(0.5, media.duration / 2), true);
    await check('seek', Math.abs(video.currentTime - Math.min(0.5, media.duration / 2)) < 0.2, `${video.currentTime.toFixed(3)}`);

    // Timeline semantics: left = start, right = end, middle = playhead only.
    // The window is hidden during --uitest, so layout is stubbed: this checks the handler math.
    const fakeRect = { left: 0, top: 0, right: 800, bottom: 20, width: 800, height: 20, x: 0, y: 0 };
    const realRect = track.getBoundingClientRect.bind(track);
    track.getBoundingClientRect = () => fakeRect;

    const at = (fraction) => fakeRect.left + fakeRect.width * fraction;
    const fire = (type, button, clientX) => timeline.dispatchEvent(new PointerEvent(type, {
      button,
      buttons: type === 'pointerup' ? 0 : (button === 0 ? 1 : button === 2 ? 2 : 4),
      clientX,
      clientY: fakeRect.top + fakeRect.height / 2,
      bubbles: true,
      cancelable: true,
      pointerId: 1,
    }));

    fire('pointerdown', 0, at(0.25));
    const expectedIn = media.duration * 0.25;
    await check('left click sets in', Math.abs(state.trimIn - expectedIn) < 0.2,
      `in=${state.trimIn.toFixed(3)} expected=${expectedIn.toFixed(3)}`);
    await check('left click moves playhead', Math.abs(state.playhead - state.trimIn) < 0.05,
      `playhead=${state.playhead.toFixed(3)}`);
    fire('pointerup', 0, at(0.25));
    stopPlayback(); // releasing a marker starts playback now

    fire('pointerdown', 2, at(0.8));
    const expectedOut = media.duration * 0.8;
    await check('right click sets out', Math.abs(state.trimOut - expectedOut) < 0.2,
      `out=${state.trimOut.toFixed(3)} expected=${expectedOut.toFixed(3)}`);
    await check('right click moves playhead', Math.abs(state.playhead - state.trimOut) < 0.05,
      `playhead=${state.playhead.toFixed(3)}`);
    fire('pointerup', 2, at(0.8));
    stopPlayback();

    const inBefore = state.trimIn;
    const outBefore = state.trimOut;
    fire('pointerdown', 1, at(0.5));
    fire('pointerup', 1, at(0.5));
    await check('middle click only scrubs',
      state.trimIn === inBefore && state.trimOut === outBefore
        && Math.abs(state.playhead - media.duration * 0.5) < 0.2,
      `in=${state.trimIn.toFixed(3)} out=${state.trimOut.toFixed(3)} playhead=${state.playhead.toFixed(3)}`);

    // Dragging the end handle must keep the playhead on it.
    fire('pointerdown', 0, at(0.8));
    fire('pointermove', 0, at(0.6));
    await check('drag end keeps playhead on it',
      Math.abs(state.playhead - state.trimOut) < 0.05,
      `out=${state.trimOut.toFixed(3)} playhead=${state.playhead.toFixed(3)}`);
    fire('pointerup', 0, at(0.6));

    track.getBoundingClientRect = realRect;
    state.trimIn = 0;
    state.trimOut = media.duration;
    renderTimeline();
    renderFields();

    // Undo / redo over the selection and the crop.
    resetHistory();
    state.crop = fullFrame({ w: media.displayWidth, h: media.displayHeight });
    renderAll();

    const key = (k, mods = {}) => document.dispatchEvent(new KeyboardEvent('keydown', {
      key: k, bubbles: true, cancelable: true, ...mods,
    }));

    fire('pointerdown', 0, at(0.5));
    fire('pointerup', 0, at(0.5));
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
    await check('reset crop applied', afterResetCrop.w === evenDown(media.displayWidth),
      `${afterResetCrop.w}x${afterResetCrop.h}`);
    key('z', { ctrlKey: true });
    await check('ctrl+z restores the crop', state.crop.w === 320 && state.crop.h === 320,
      `${state.crop.w}x${state.crop.h}`);

    // Releasing an in/out marker starts playback: from the new start, or the tail before the end.
    stopPlayback();
    fire('pointerdown', 0, at(0.3));
    fire('pointerup', 0, at(0.3));
    await new Promise((r) => setTimeout(r, 200));
    await check('releasing in starts playback',
      state.playing && video.currentTime >= state.trimIn - 0.15,
      `playing=${state.playing} t=${video.currentTime.toFixed(2)} in=${state.trimIn.toFixed(2)}`);
    stopPlayback();

    fire('pointerdown', 2, at(0.8));
    fire('pointerup', 2, at(0.8));
    await new Promise((r) => setTimeout(r, 200));
    const tailStart = Math.max(state.trimIn, state.trimOut - 2);
    await check('releasing out plays the tail',
      state.playing && video.currentTime >= tailStart - 0.15,
      `playing=${state.playing} t=${video.currentTime.toFixed(2)} tail=${tailStart.toFixed(2)}`);
    stopPlayback();

    resetHistory();
    state.crop = fullFrame({ w: media.displayWidth, h: media.displayHeight });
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
    // Fit the real frame into the stubbed stage, whatever its aspect is.
    const cropScale = Math.min(stageRect.width / media.displayWidth, stageRect.height / media.displayHeight);
    const fitX = (stageRect.width - media.displayWidth * cropScale) / 2;
    const fitY = (stageRect.height - media.displayHeight * cropScale) / 2;
    const toStageX = (x) => fitX + x * cropScale;
    const toStageY = (y) => fitY + y * cropScale;

    const seHandle = cropbox.querySelector('.handle[data-h="se"]');
    const startX = toStageX(state.crop.x + state.crop.w);
    const startY = toStageY(state.crop.y + state.crop.h);
    const cropEvent = (type, clientX, clientY, modifiers = {}) => new PointerEvent(type, {
      button: 0, buttons: type === 'pointerup' ? 0 : 1,
      clientX, clientY, bubbles: true, cancelable: true, pointerId: 2,
      ...modifiers,
    });

    seHandle.dispatchEvent(cropEvent('pointerdown', startX, startY));
    // 576x320 is ~1.8, inside the snap tolerance of 16:9.
    seHandle.dispatchEvent(cropEvent('pointermove', startX + 256 * cropScale, startY));
    const snappedRatio = state.crop.w / state.crop.h;
    await check('crop snaps to 16:9', Math.abs(snappedRatio - 16 / 9) < 0.01,
      `${state.crop.w}x${state.crop.h} ratio=${snappedRatio.toFixed(4)}`);
    await check('active guide is 16:9', state.guide && state.guide.active === '16:9',
      `active=${state.guide && state.guide.active}`);
    await check('guides visible while dragging',
      guides.hidden === false && guides.querySelectorAll('.guide').length === 4,
      `hidden=${guides.hidden} count=${guides.querySelectorAll('.guide').length}`);

    seHandle.dispatchEvent(cropEvent('pointerup', startX + 320, startY));
    await check('guides hidden after drag', guides.hidden === true, `hidden=${guides.hidden}`);

    // A free ratio must not snap.
    state.crop = { x: 0, y: 0, w: 320, h: 320 };
    renderCrop();
    seHandle.dispatchEvent(cropEvent('pointerdown', startX, startY));
    seHandle.dispatchEvent(cropEvent('pointermove', startX + 50 * cropScale, startY));
    await check('no snap on a free ratio', state.guide && state.guide.active === null,
      `active=${state.guide && state.guide.active} crop=${state.crop.w}x${state.crop.h}`);
    seHandle.dispatchEvent(cropEvent('pointerup', startX + 50 * cropScale, startY));

    // Shift locks the ratio the drag started with; Alt grows from the centre.
    state.crop = { x: 0, y: 0, w: 320, h: 200 }; // 1.6:1
    renderCrop();
    seHandle.dispatchEvent(cropEvent('pointerdown', toStageX(320), toStageY(200)));
    seHandle.dispatchEvent(cropEvent('pointermove', toStageX(420), toStageY(200), { shiftKey: true }));
    const shiftRatio = state.crop.w / state.crop.h;
    await check('shift keeps the starting ratio', Math.abs(shiftRatio - 1.6) < 0.02,
      `${state.crop.w}x${state.crop.h} ratio=${shiftRatio.toFixed(3)}`);
    seHandle.dispatchEvent(cropEvent('pointerup', toStageX(420), toStageY(200)));

    state.crop = { x: 100, y: 100, w: 200, h: 200 };
    renderCrop();
    const eHandle = cropbox.querySelector('.handle[data-h="e"]');
    const eX = toStageX(100 + 200);
    const eY = toStageY(100 + 100);
    eHandle.dispatchEvent(cropEvent('pointerdown', eX, eY));
    eHandle.dispatchEvent(cropEvent('pointermove', eX + 50 * cropScale, eY, { altKey: true }));
    const centreX = state.crop.x + state.crop.w / 2;
    await check('alt grows from the centre',
      state.crop.x === 50 && state.crop.w === 300 && Math.abs(centreX - 200) < 0.6,
      `x=${state.crop.x} w=${state.crop.w} centre=${centreX}`);
    eHandle.dispatchEvent(cropEvent('pointerup', eX + 50 * cropScale, eY));

    stage.getBoundingClientRect = realStageRect;
    state.crop = fullFrame({ w: media.displayWidth, h: media.displayHeight });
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
      copyAudio: false,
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

    await invoke('start_export', { payload: { ...payload, format: 'gif' } });
    const gif = await waitDone();
    await check('export gif', !!(gif && gif.ok), gif ? (gif.path || gif.error) : 'timeout');

    // Transcription, when faster-whisper is configured on this machine.
    if (state.whisper && state.whisper.available) {
      try {
        const t = await invoke('transcribe', {
          path: clip,
          start: 0,
          end: Math.min(3, media.duration),
          outputWidth: media.displayWidth,
          outputHeight: media.displayHeight,
        });
        await check('transcribe', typeof t.srt === 'string' && t.srt.endsWith('.srt'),
          `${t.words} words, language ${t.language}, ${t.ass.endsWith('.ass') ? 'ass ok' : 'no ass'}`);
      } catch (err) {
        await check('transcribe', false, String(err));
      }
    } else {
      await report('info whisper not configured, skipping transcription');
    }

    // Opening a clip starts playback by itself.
    stopPlayback();
    await openPath(clip);
    await new Promise((r) => setTimeout(r, 400));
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
