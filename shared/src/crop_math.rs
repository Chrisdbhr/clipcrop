//! Pure geometry, time and naming helpers shared by the UI and the export builder.
//! No I/O here: every function is unit-tested.

/// Integer rectangle, used for crop and output geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

/// Integer size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SizeI {
    pub w: i32,
    pub h: i32,
}

impl SizeI {
    pub const fn new(w: i32, h: i32) -> Self {
        Self { w, h }
    }
}

/// Floating rectangle in display (post-rotation) pixel space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Which edge/corner a resize drag holds fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    None,
    Left,
    Top,
    Right,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Move,
}

impl Handle {
    pub fn has_left(self) -> bool {
        matches!(self, Handle::Left | Handle::TopLeft | Handle::BottomLeft)
    }

    pub fn has_right(self) -> bool {
        matches!(self, Handle::Right | Handle::TopRight | Handle::BottomRight)
    }

    pub fn has_top(self) -> bool {
        matches!(self, Handle::Top | Handle::TopLeft | Handle::TopRight)
    }

    pub fn has_bottom(self) -> bool {
        matches!(
            self,
            Handle::Bottom | Handle::BottomLeft | Handle::BottomRight
        )
    }
}

/// Smallest crop edge we accept (H.264 wants even numbers; 16 is a safe building block).
pub const MIN_CROP: i32 = 16;

/// Frame rates at or below this are treated as invalid.
pub const MIN_FPS: f64 = 0.1;

/// Largest even integer <= v, never negative.
pub fn even_down(v: f64) -> i32 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    ((v / 2.0).floor() as i32) * 2
}

/// Largest even integer <= v, allowing negatives (canvas coordinates can leave the picture).
pub fn even_floor(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    ((v / 2.0).floor() as i32) * 2
}

/// Smallest even integer >= v, never below [`MIN_CROP`].
pub fn even_up(v: f64) -> i32 {
    if !v.is_finite() || v <= MIN_CROP as f64 {
        return MIN_CROP;
    }
    ((v / 2.0).ceil() as i32) * 2
}

/// Rounds a rectangle's position and size to even numbers.
pub fn normalize(r: RectF) -> RectI {
    RectI::new(
        even_down(r.x),
        even_down(r.y),
        even_down(r.w).max(MIN_CROP),
        even_down(r.h).max(MIN_CROP),
    )
}

fn without_odd(v: i32) -> i32 {
    v - (v % 2)
}

/// Clamps a rectangle inside a frame, keeping it even and at least [`MIN_CROP`].
pub fn clamp(r: RectI, frame: SizeI) -> RectI {
    let mut max_w = without_odd(even_down(frame.w as f64));
    let mut max_h = without_odd(even_down(frame.h as f64));
    if max_w < MIN_CROP {
        max_w = even_down(frame.w as f64).max(2);
    }
    if max_h < MIN_CROP {
        max_h = even_down(frame.h as f64).max(2);
    }

    let w = even_down(r.w as f64).clamp(MIN_CROP.min(max_w), max_w);
    let h = even_down(r.h as f64).clamp(MIN_CROP.min(max_h), max_h);
    let x = even_down(r.x as f64).clamp(0, (max_w - w).max(0));
    let y = even_down(r.y as f64).clamp(0, (max_h - h).max(0));
    RectI::new(x, y, w, h)
}

/// Full-frame crop for a given frame size.
pub fn full_frame(frame: SizeI) -> RectI {
    clamp(RectI::new(0, 0, frame.w, frame.h), frame)
}

/// True when the crop covers the whole frame.
pub fn is_full_frame(crop: RectI, frame: SizeI) -> bool {
    crop.x == 0
        && crop.y == 0
        && crop.w == even_down(frame.w as f64)
        && crop.h == even_down(frame.h as f64)
}

/// Resizes a rectangle to a target aspect ratio, keeping the given anchor edges fixed.
pub fn with_aspect(r: RectI, frame: SizeI, aspect: f64, anchor: Handle) -> RectI {
    if aspect <= 0.0 || !aspect.is_finite() {
        return clamp(r, frame);
    }

    let width_drives = match anchor {
        Handle::Left | Handle::Right => false,
        Handle::Top | Handle::Bottom => true,
        _ => r.w as f64 / r.h.max(1) as f64 >= aspect,
    };

    let (mut w, mut h) = (r.w, r.h);
    if width_drives {
        h = ((w as f64 / aspect).round() as i32).max(MIN_CROP);
    } else {
        w = ((h as f64 * aspect).round() as i32).max(MIN_CROP);
    }
    w = even_up(w as f64);
    h = even_up(h as f64);

    let mut x = r.x;
    let mut y = r.y;
    if anchor.has_left() {
        x = r.x + r.w - w;
    }
    if anchor.has_top() {
        y = r.y + r.h - h;
    }
    clamp(RectI::new(x, y, w, h), frame)
}

/// Applies a resize drag to a rectangle, honouring an optional aspect ratio.
pub fn resize(
    start: RectI,
    frame: SizeI,
    handle: Handle,
    dx: i32,
    dy: i32,
    aspect: Option<f64>,
) -> RectI {
    let (mut left, mut top) = (start.x, start.y);
    let (mut right, mut bottom) = (start.right(), start.bottom());

    if handle.has_left() {
        left += dx;
    }
    if handle.has_right() {
        right += dx;
    }
    if handle.has_top() {
        top += dy;
    }
    if handle.has_bottom() {
        bottom += dy;
    }

    if right - left < MIN_CROP {
        if handle.has_left() {
            left = right - MIN_CROP;
        } else {
            right = left + MIN_CROP;
        }
    }
    if bottom - top < MIN_CROP {
        if handle.has_top() {
            top = bottom - MIN_CROP;
        } else {
            bottom = top + MIN_CROP;
        }
    }

    let r = clamp(RectI::new(left, top, right - left, bottom - top), frame);
    match aspect {
        Some(a) if a > 0.0 => with_aspect(r, frame, a, handle),
        _ => r,
    }
}

/// Moves a rectangle by a delta, staying inside the frame.
pub fn move_rect(start: RectI, frame: SizeI, dx: i32, dy: i32) -> RectI {
    clamp(
        RectI::new(start.x + dx, start.y + dy, start.w, start.h),
        frame,
    )
}

/// Part of a rectangle that falls inside a frame; zero-sized when they do not overlap.
pub fn intersect(r: RectI, frame: SizeI) -> RectI {
    let left = r.x.max(0);
    let top = r.y.max(0);
    let right = r.right().min(frame.w);
    let bottom = r.bottom().min(frame.h);
    if right <= left || bottom <= top {
        RectI::new(left, top, 0, 0)
    } else {
        RectI::new(left, top, right - left, bottom - top)
    }
}

/// True when any edge of the rectangle leaves the frame.
pub fn extends_outside(r: RectI, frame: SizeI) -> bool {
    r.x < 0 || r.y < 0 || r.right() > frame.w || r.bottom() > frame.h
}

/// Clamps a crop that may extend past the frame, keeping it even and at least [`MIN_CROP`]
/// pixels overlapping the picture on each axis.
///
/// A crop that leaves the frame is how extra canvas is added: the video is placed inside the
/// rectangle and the uncovered margin is filled (black or blurred). Requiring a small overlap
/// keeps the crop reachable from the preview instead of letting it drift fully off screen.
pub fn clamp_canvas(r: RectI, frame: SizeI) -> RectI {
    let w = even_down(r.w as f64).max(MIN_CROP);
    let h = even_down(r.h as f64).max(MIN_CROP);

    let min_x = MIN_CROP - w;
    let max_x = without_odd(even_down((frame.w - MIN_CROP) as f64));
    let min_y = MIN_CROP - h;
    let max_y = without_odd(even_down((frame.h - MIN_CROP) as f64));

    let x = even_floor(r.x as f64);
    let y = even_floor(r.y as f64);
    let x = if min_x <= max_x {
        x.clamp(min_x, max_x)
    } else {
        even_down((frame.w - w) as f64 / 2.0)
    };
    let y = if min_y <= max_y {
        y.clamp(min_y, max_y)
    } else {
        even_down((frame.h - h) as f64 / 2.0)
    };

    RectI::new(x, y, w, h)
}

/// Longest side the export ever uses. A 4K crop is downscaled to this, keeping the aspect.
///
/// Full HD is the ceiling on purpose: a personal clip is posted at 1080p at most, and encoding
/// 2160x2160 costs four times the time for pixels nobody will see.
pub const MAX_OUTPUT_SIDE: i32 = 1920;

/// Caps a size to [`MAX_OUTPUT_SIDE`] on its longest side, keeping the aspect and staying even.
pub fn cap_output(size: SizeI) -> SizeI {
    let longest = size.w.max(size.h);
    if longest <= MAX_OUTPUT_SIDE {
        return size;
    }
    let scale = MAX_OUTPUT_SIDE as f64 / longest as f64;
    SizeI::new(
        even_down(size.w as f64 * scale).max(2),
        even_down(size.h as f64 * scale).max(2),
    )
}

/// Resolves the requested output size; zero means "same as the crop". Result is always even.
pub fn output_size(requested_w: i32, requested_h: i32, crop: RectI) -> SizeI {
    let mut w = if requested_w > 0 {
        even_up(requested_w as f64)
    } else {
        even_down(crop.w as f64)
    };
    let mut h = if requested_h > 0 {
        even_up(requested_h as f64)
    } else {
        even_down(crop.h as f64)
    };
    if w < 2 {
        w = 2;
    }
    if h < 2 {
        h = 2;
    }
    cap_output(SizeI::new(w, h))
}

/// Fits a size into a box keeping aspect, returning the box-relative rect (letterbox).
pub fn fit_rect(content: SizeI, area: SizeI) -> RectF {
    if content.w <= 0 || content.h <= 0 || area.w <= 0 || area.h <= 0 {
        return RectF::new(0.0, 0.0, 0.0, 0.0);
    }
    let scale = (area.w as f64 / content.w as f64).min(area.h as f64 / content.h as f64);
    let w = content.w as f64 * scale;
    let h = content.h as f64 * scale;
    RectF::new((area.w as f64 - w) / 2.0, (area.h as f64 - h) / 2.0, w, h)
}

/// Maps a rectangle from content space into box space using a fitted content rect.
pub fn to_box(rect: RectF, fitted: RectF, content: SizeI) -> RectF {
    if content.w <= 0 || content.h <= 0 {
        return RectF::new(0.0, 0.0, 0.0, 0.0);
    }
    let sx = fitted.w / content.w as f64;
    let sy = fitted.h / content.h as f64;
    RectF::new(
        fitted.x + rect.x * sx,
        fitted.y + rect.y * sy,
        rect.w * sx,
        rect.h * sy,
    )
}

/// Maps a rectangle from box space back into content space.
pub fn from_box(rect: RectF, fitted: RectF, content: SizeI) -> RectF {
    if fitted.w <= 0.0 || fitted.h <= 0.0 {
        return RectF::new(0.0, 0.0, 0.0, 0.0);
    }
    let sx = content.w as f64 / fitted.w;
    let sy = content.h as f64 / fitted.h;
    RectF::new(
        (rect.x - fitted.x) * sx,
        (rect.y - fitted.y) * sy,
        rect.w * sx,
        rect.h * sy,
    )
}

/// Display (post-autorotate) size for a coded size plus rotation side data.
pub fn apply_rotation(coded_w: i32, coded_h: i32, rotation: i32) -> SizeI {
    match normalize_rotation(rotation) {
        90 | 270 => SizeI::new(coded_h, coded_w),
        _ => SizeI::new(coded_w, coded_h),
    }
}

/// Normalizes any rotation to 0/90/180/270. Positive values rotate counter-clockwise, matching
/// what ffprobe reports (a clip needing 90° clockwise shows -90).
pub fn normalize_rotation(rotation: i32) -> i32 {
    let mut r = rotation % 360;
    if r < 0 {
        r += 360;
    }
    match r {
        45..=134 => 90,
        135..=224 => 180,
        225..=314 => 270,
        _ => 0,
    }
}

/// Converts a display-space rectangle to coded space for the measured ffmpeg convention:
/// side-data +90 rotates counter-clockwise, -90 (270) clockwise.
pub fn display_to_coded(crop: RectI, coded: SizeI, rotation: i32) -> RectI {
    let (cw, ch) = (coded.w, coded.h);
    match normalize_rotation(rotation) {
        90 => RectI::new(cw - crop.y - crop.h, crop.x, crop.h, crop.w),
        180 => RectI::new(cw - crop.x - crop.w, ch - crop.y - crop.h, crop.w, crop.h),
        270 => RectI::new(crop.y, ch - crop.x - crop.w, crop.h, crop.w),
        _ => crop,
    }
}

/// Inverse of [`display_to_coded`].
pub fn coded_to_display(crop: RectI, coded: SizeI, rotation: i32) -> RectI {
    let (cw, ch) = (coded.w, coded.h);
    match normalize_rotation(rotation) {
        90 => RectI::new(crop.y, cw - crop.x - crop.w, crop.h, crop.w),
        180 => RectI::new(cw - crop.x - crop.w, ch - crop.y - crop.h, crop.w, crop.h),
        270 => RectI::new(ch - crop.y - crop.h, crop.x, crop.h, crop.w),
        _ => crop,
    }
}

/// Formats seconds as mm:ss.mmm (hours folded into the minutes field).
pub fn format_time(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    let total_ms = (s * 1000.0).round() as u64;
    let minutes = total_ms / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let millis = total_ms % 1000;
    format!("{minutes:02}:{secs:02}.{millis:03}")
}

/// Parses mm:ss.mmm, mm:ss, ss.mmm or a raw number of seconds.
pub fn parse_time(text: &str) -> Option<f64> {
    let trimmed = text.trim().replace(',', ".");
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for part in parts {
        if part.is_empty() {
            return None;
        }
        let value: f64 = part.parse().ok()?;
        if value < 0.0 {
            return None;
        }
        total = total * 60.0 + value;
    }
    if total < 0.0 {
        return None;
    }
    Some(total)
}

/// Snaps a timestamp to the nearest frame boundary.
pub fn snap_to_frame(seconds: f64, fps: f64) -> f64 {
    if fps < MIN_FPS {
        return seconds.max(0.0);
    }
    (seconds * fps).round().max(0.0) / fps
}

/// Clamps a timestamp into [0, duration].
pub fn clamp_time(seconds: f64, duration: f64) -> f64 {
    if duration <= 0.0 {
        return seconds.max(0.0);
    }
    seconds.clamp(0.0, duration)
}

/// Steps a timestamp by whole frames, clamped to [0, duration] and frame-snapped.
pub fn step_frames(seconds: f64, frames: i32, fps: f64, duration: f64) -> f64 {
    if fps < MIN_FPS {
        return clamp_time(seconds, duration);
    }
    clamp_time(snap_to_frame(seconds + frames as f64 / fps, fps), duration)
}

/// Steps a timestamp by whole seconds, clamped to [0, duration] and frame-snapped.
pub fn step_seconds(seconds: f64, delta: f64, fps: f64, duration: f64) -> f64 {
    clamp_time(snap_to_frame(seconds + delta, fps), duration)
}

/// Output file name for a source stem: `stem_clip.mp4`, then `stem_clip2.mp4`…
pub fn clip_name(stem: &str, index: u32) -> String {
    if index <= 1 {
        format!("{stem}_clip.mp4")
    } else {
        format!("{stem}_clip{index}.mp4")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_rounding_goes_the_expected_direction() {
        assert_eq!(even_down(201.0), 200);
        assert_eq!(even_down(200.0), 200);
        assert_eq!(even_down(1.9), 0);
        assert_eq!(even_down(-5.0), 0);

        assert_eq!(even_up(201.0), 202);
        assert_eq!(even_up(200.0), 200);
        assert_eq!(even_up(2.0), MIN_CROP);
        assert_eq!(even_up(0.0), MIN_CROP);
    }

    #[test]
    fn clamp_keeps_the_crop_even_and_inside() {
        let frame = SizeI::new(1921, 1081);
        let r = clamp(RectI::new(3, 7, 1919, 1075), frame);

        assert_eq!(r.x % 2, 0);
        assert_eq!(r.y % 2, 0);
        assert_eq!(r.w % 2, 0);
        assert_eq!(r.h % 2, 0);
        assert!(r.right() <= 1920);
        assert!(r.bottom() <= 1080);
    }

    #[test]
    fn clamp_shrinks_oversized_and_grows_tiny_crops() {
        assert_eq!(
            clamp(RectI::new(0, 0, 5000, 5000), SizeI::new(1920, 1080)),
            RectI::new(0, 0, 1920, 1080)
        );
        let tiny = clamp(RectI::new(100, 100, 2, 2), SizeI::new(1920, 1080));
        assert_eq!((tiny.w, tiny.h), (MIN_CROP, MIN_CROP));
    }

    #[test]
    fn full_frame_detection_needs_every_edge() {
        let frame = SizeI::new(1920, 1080);
        assert!(is_full_frame(RectI::new(0, 0, 1920, 1080), frame));
        assert!(!is_full_frame(RectI::new(0, 0, 1918, 1080), frame));
        assert!(!is_full_frame(RectI::new(2, 0, 1918, 1080), frame));
    }

    #[test]
    fn resize_from_bottom_right_moves_only_the_far_edges() {
        let frame = SizeI::new(1920, 1080);
        let start = RectI::new(100, 100, 400, 400);
        let r = resize(start, frame, Handle::BottomRight, 100, 50, None);

        assert_eq!((r.x, r.y), (100, 100));
        assert_eq!((r.w, r.h), (500, 450));
    }

    #[test]
    fn resize_never_drops_below_the_minimum() {
        let frame = SizeI::new(1920, 1080);
        let r = resize(
            RectI::new(100, 100, 400, 400),
            frame,
            Handle::Right,
            -1000,
            0,
            None,
        );
        assert_eq!(r.w, MIN_CROP);
        assert!(r.x >= 0);
    }

    #[test]
    fn resize_with_aspect_keeps_the_ratio() {
        let frame = SizeI::new(1920, 1080);
        let r = resize(
            RectI::new(0, 0, 400, 200),
            frame,
            Handle::BottomRight,
            200,
            300,
            Some(2.0),
        );
        let ratio = r.w as f64 / r.h as f64;
        assert!((ratio - 2.0).abs() < 0.05, "ratio was {ratio}");
    }

    #[test]
    fn aspect_anchors_the_untouched_edge() {
        let frame = SizeI::new(1920, 1080);
        let start = RectI::new(500, 100, 400, 200);
        let r = with_aspect(start, frame, 2.0, Handle::Left);
        assert_eq!(r.right(), 900);
        assert_eq!(r.w % 2, 0);
    }

    #[test]
    fn move_is_clamped_to_the_frame() {
        let r = move_rect(
            RectI::new(0, 0, 400, 400),
            SizeI::new(1920, 1080),
            -100,
            -100,
        );
        assert_eq!((r.x, r.y), (0, 0));
    }

    #[test]
    fn intersection_is_the_visible_slice_of_an_outside_crop() {
        let frame = SizeI::new(1920, 1080);
        assert_eq!(
            intersect(RectI::new(-100, -50, 800, 600), frame),
            RectI::new(0, 0, 700, 550)
        );
        assert_eq!(
            intersect(RectI::new(1800, 1000, 400, 400), frame),
            RectI::new(1800, 1000, 120, 80)
        );
        assert_eq!(
            intersect(RectI::new(-800, 0, 400, 400), frame),
            RectI::new(0, 0, 0, 0)
        );
    }

    #[test]
    fn outside_detection_checks_every_edge() {
        let frame = SizeI::new(1920, 1080);
        assert!(!extends_outside(RectI::new(0, 0, 1920, 1080), frame));
        assert!(extends_outside(RectI::new(-2, 0, 1920, 1080), frame));
        assert!(extends_outside(RectI::new(0, 0, 1922, 1080), frame));
        assert!(extends_outside(RectI::new(0, 1000, 100, 100), frame));
    }

    #[test]
    fn canvas_clamp_allows_extra_room_and_keeps_some_picture_visible() {
        let frame = SizeI::new(1920, 1080);
        let tall = clamp_canvas(RectI::new(656, -400, 608, 1880), frame);
        assert_eq!(tall, RectI::new(656, -400, 608, 1880));

        // A crop dragged fully off screen is pulled back until [`MIN_CROP`] pixels overlap.
        let lost = clamp_canvas(RectI::new(-5000, -5000, 608, 1080), frame);
        assert_eq!(lost.x, MIN_CROP - 608);
        assert_eq!(lost.y, MIN_CROP - 1080);
        assert_eq!(lost.right(), MIN_CROP);
        assert_eq!(lost.bottom(), MIN_CROP);

        // Values stay even, and size is never below the minimum.
        let tiny = clamp_canvas(RectI::new(3, 3, 2, 2), frame);
        assert_eq!((tiny.w, tiny.h), (MIN_CROP, MIN_CROP));
        assert_eq!(tiny.x % 2, 0);
        assert_eq!(tiny.y % 2, 0);
    }

    #[test]
    fn output_size_defaults_to_the_crop_and_forces_even() {
        assert_eq!(
            output_size(0, 0, RectI::new(0, 0, 1520, 880)),
            SizeI::new(1520, 880)
        );
        assert_eq!(
            output_size(1279, 721, RectI::new(0, 0, 1520, 880)),
            SizeI::new(1280, 722)
        );
    }

    #[test]
    fn output_size_caps_the_longest_side_at_full_hd() {
        // A 2160x2160 crop of a 4K recording comes out at 1920x1920, not 2160x2160.
        assert_eq!(
            output_size(0, 0, RectI::new(838, 0, 2160, 2160)),
            SizeI::new(1920, 1920)
        );
        // 16:9 keeps its aspect: 3840x2160 becomes 1920x1080.
        assert_eq!(
            output_size(0, 0, RectI::new(0, 0, 3840, 2160)),
            SizeI::new(1920, 1080)
        );
        // A vertical 9:16 crop is bounded by its height.
        assert_eq!(
            output_size(0, 0, RectI::new(0, 0, 2160, 3840)),
            SizeI::new(1080, 1920)
        );
        // Nothing small is ever upscaled.
        assert_eq!(
            output_size(0, 0, RectI::new(0, 0, 1280, 720)),
            SizeI::new(1280, 720)
        );
        // An explicit request is capped too.
        assert_eq!(
            output_size(2560, 1440, RectI::new(0, 0, 3840, 2160)),
            SizeI::new(1920, 1080)
        );
    }

    #[test]
    fn fit_and_mapping_are_inverse() {
        let content = SizeI::new(1920, 1080);
        let fitted = fit_rect(content, SizeI::new(1000, 700));
        let rect = RectF::new(200.0, 100.0, 1520.0, 880.0);

        let boxed = to_box(rect, fitted, content);
        let back = from_box(boxed, fitted, content);

        assert!((back.x - rect.x).abs() < 0.001);
        assert!((back.y - rect.y).abs() < 0.001);
        assert!((back.w - rect.w).abs() < 0.001);
        assert!((back.h - rect.h).abs() < 0.001);
    }

    #[test]
    fn fit_rect_letterboxes_wide_content() {
        let f = fit_rect(SizeI::new(1920, 1080), SizeI::new(1000, 1000));
        assert!((f.w - 1000.0).abs() < 0.01);
        assert!((f.h - 562.5).abs() < 0.01);
        assert!((f.y - 218.75).abs() < 0.01);
    }

    #[test]
    fn rotation_swaps_axes_for_right_angles() {
        assert_eq!(apply_rotation(1920, 1080, 0), SizeI::new(1920, 1080));
        assert_eq!(apply_rotation(1920, 1080, 90), SizeI::new(1080, 1920));
        assert_eq!(apply_rotation(1920, 1080, 180), SizeI::new(1920, 1080));
        assert_eq!(apply_rotation(1920, 1080, 270), SizeI::new(1080, 1920));
        assert_eq!(apply_rotation(1920, 1080, -90), SizeI::new(1080, 1920));
    }

    #[test]
    fn rotation_keeps_the_sign_meaning() {
        assert_eq!(normalize_rotation(90), 90);
        assert_eq!(normalize_rotation(-90), 270);
        assert_eq!(normalize_rotation(-180), 180);
        assert_eq!(normalize_rotation(630), 270);
        assert_eq!(normalize_rotation(360), 0);
    }

    #[test]
    fn rotation_mapping_matches_the_measured_autorotate() {
        // Measured: 640x360 quad clip (TL red, TR green, BL blue, BR yellow) with rotation +90
        // shows green at the display top-left, i.e. ffmpeg autorotates counter-clockwise.
        let coded = SizeI::new(640, 360);
        assert_eq!(
            display_to_coded(RectI::new(0, 0, 180, 320), coded, 90),
            RectI::new(320, 0, 320, 180)
        );
        assert_eq!(
            display_to_coded(RectI::new(180, 320, 180, 320), coded, 90),
            RectI::new(0, 180, 320, 180)
        );
    }

    #[test]
    fn rotation_mapping_round_trips() {
        let coded = SizeI::new(1920, 1080);
        for rotation in [0, 90, 180, 270] {
            let display = apply_rotation(coded.w, coded.h, rotation);
            let crop = clamp(RectI::new(200, 100, 1000, 600), display);
            let back = coded_to_display(display_to_coded(crop, coded, rotation), coded, rotation);
            assert_eq!(back, crop, "rotation {rotation}");
        }
    }

    #[test]
    fn time_is_formatted_as_minutes_seconds_millis() {
        assert_eq!(format_time(0.0), "00:00.000");
        assert_eq!(format_time(4.0), "00:04.000");
        assert_eq!(format_time(61.5), "01:01.500");
        assert_eq!(format_time(3600.25), "60:00.250");
    }

    #[test]
    fn time_parsing_accepts_common_notations() {
        assert_eq!(parse_time("00:02.500"), Some(2.5));
        assert_eq!(parse_time("1:02"), Some(62.0));
        assert_eq!(parse_time("2.5"), Some(2.5));
        assert_eq!(parse_time("1,5"), Some(1.5));
        assert!((parse_time("00:00.033").unwrap() - 0.033).abs() < 1e-9);
    }

    #[test]
    fn time_parsing_rejects_garbage() {
        for bad in ["", "abc", "-1:00", "1:2:3:4"] {
            assert_eq!(parse_time(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn frame_steps_snap_and_clamp() {
        let fps = 25.0;
        assert!((step_frames(0.0, 1, fps, 10.0) - 0.04).abs() < 1e-9);
        assert_eq!(step_frames(0.0, -1, fps, 10.0), 0.0);
        assert_eq!(step_frames(10.0, 5, fps, 10.0), 10.0);
        assert_eq!(step_seconds(9.9, 1.0, fps, 10.0), 10.0);
        assert_eq!(step_seconds(0.1, -1.0, fps, 10.0), 0.0);
    }

    #[test]
    fn clip_names_never_repeat() {
        assert_eq!(clip_name("vid", 1), "vid_clip.mp4");
        assert_eq!(clip_name("vid", 2), "vid_clip2.mp4");
        assert_eq!(clip_name("my video", 3), "my video_clip3.mp4");
    }
}
