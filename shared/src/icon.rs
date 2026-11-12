//! Application icon drawn in code (no asset file) and installed on the window handle.

use windows_sys::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BITMAPV5HEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
    HBITMAP, HDC,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, HICON, ICON_BIG, ICON_SMALL, ICONINFO, SendMessageW,
    WM_SETICON,
};

/// Colours of the generated icon.
const BACKGROUND: (u8, u8, u8, u8) = (0x1c, 0x1c, 0x1c, 0xff);
const ACCENT: (u8, u8, u8, u8) = (0x4f, 0x9b, 0xe0, 0xff);
const MARK: (u8, u8, u8, u8) = (0xf2, 0xf2, 0xf2, 0xff);

/// Renders the icon as straight RGBA pixels, top-left origin.
///
/// The design is the app's job in one glyph: a dark rounded square, a blue frame (the crop) and two
/// white corner marks (the trim handles).
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let size = size.max(8);
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let radius = (size as f32 * 0.22).max(1.0);

    let inset = (size as f32 * 0.16).round() as i32;
    let frame = inset.max(1);
    let border = ((size as f32 * 0.07).round() as i32).max(1);
    let mark = ((size as f32 * 0.16).round() as i32).max(2);
    let thickness = ((size as f32 * 0.06).round() as i32).max(1);

    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let colour = if !inside_rounded(x, y, size as i32, radius) {
                (0, 0, 0, 0)
            } else if is_corner_mark(x, y, size as i32, mark, thickness) {
                MARK
            } else if inside_frame(x, y, size as i32, frame, border) {
                ACCENT
            } else {
                BACKGROUND
            };

            let index = ((y as u32 * size + x as u32) * 4) as usize;
            pixels[index] = colour.0;
            pixels[index + 1] = colour.1;
            pixels[index + 2] = colour.2;
            pixels[index + 3] = colour.3;
        }
    }
    pixels
}

fn inside_rounded(x: i32, y: i32, size: i32, radius: f32) -> bool {
    let r = radius;
    let near_left = (x as f32) < r;
    let near_top = (y as f32) < r;
    let near_right = (x as f32) >= size as f32 - r;
    let near_bottom = (y as f32) >= size as f32 - r;

    let corner = |cx: f32, cy: f32| {
        let dx = x as f32 + 0.5 - cx;
        let dy = y as f32 + 0.5 - cy;
        dx * dx + dy * dy <= r * r
    };

    if near_left && near_top {
        return corner(r, r);
    }
    if near_right && near_top {
        return corner(size as f32 - r, r);
    }
    if near_left && near_bottom {
        return corner(r, size as f32 - r);
    }
    if near_right && near_bottom {
        return corner(size as f32 - r, size as f32 - r);
    }
    true
}

/// True on the blue frame band around the inner area.
fn inside_frame(x: i32, y: i32, size: i32, frame: i32, border: i32) -> bool {
    let left = frame;
    let top = frame;
    let right = size - frame;
    let bottom = size - frame;

    let outside_inner = x < left || y < top || x >= right || y >= bottom;
    let inside_outer_band =
        x >= left - border && y >= top - border && x < right + border && y < bottom + border;

    outside_inner && inside_outer_band && x >= 0 && y >= 0 && x < size && y < size
}

/// True on the two white corner marks (top-left and bottom-right of the crop frame).
fn is_corner_mark(x: i32, y: i32, size: i32, mark: i32, thickness: i32) -> bool {
    let frame = (size as f32 * 0.16).round() as i32;
    let left = frame;
    let top = frame;
    let right = size - frame;
    let bottom = size - frame;

    let top_left_h = y >= top - thickness && y <= top && x >= left && x <= left + mark;
    let top_left_v = x >= left && x <= left + thickness && y >= top && y <= top + mark;
    let bottom_right_h = y >= bottom && y <= bottom + thickness && x <= right && x >= right - mark;
    let bottom_right_v = x <= right && x >= right - thickness && y <= bottom && y >= bottom - mark;

    top_left_h || top_left_v || bottom_right_h || bottom_right_v
}

/// Encodes the icon as a single-image `.ico` file (32-bit BGRA with alpha), so the Windows
/// resource compiler and the installer get the same artwork that is drawn at runtime.
pub fn to_ico(pixels: &[u8], size: u32) -> Vec<u8> {
    let size = size.max(8);
    let width = size as usize;
    let height = size as usize;

    // AND mask: 1 bit per pixel, rows padded to 4 bytes, all zero (alpha does the work).
    let mask_row_bytes = width.div_ceil(32) * 4;
    let mask_len = mask_row_bytes * height;
    let xor_len = width * height * 4;

    let mut out = Vec::with_capacity(22 + 40 + xor_len + mask_len);

    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());

    // ICONDIRENTRY
    let dimension = if size >= 256 { 0u8 } else { size as u8 };
    out.push(dimension);
    out.push(dimension);
    out.push(0); // palette size
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&((40 + xor_len + mask_len) as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());

    // BITMAPINFOHEADER, height doubled: XOR bitmap followed by the AND mask.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&((height * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((xor_len + mask_len) as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    // XOR bitmap, bottom-up, BGRA.
    for y in (0..height).rev() {
        for x in 0..width {
            let index = (y * width + x) * 4;
            out.push(pixels[index + 2]);
            out.push(pixels[index + 1]);
            out.push(pixels[index]);
            out.push(pixels[index + 3]);
        }
    }

    out.extend(std::iter::repeat_n(0u8, mask_len));
    out
}

/// Installs the generated icon on a window (title bar, Alt-Tab and taskbar).
pub fn install_on_window(hwnd: isize, size: u32) -> bool {
    let pixels = icon_rgba(size);
    let Some(icon) = build_hicon(&pixels, size, size) else {
        return false;
    };

    unsafe {
        let window = hwnd as windows_sys::Win32::Foundation::HWND;
        SendMessageW(window, WM_SETICON, ICON_BIG as usize, icon as isize);
        SendMessageW(window, WM_SETICON, ICON_SMALL as usize, icon as isize);
    }
    // The window takes ownership of the handle; it is released with the window.
    true
}

fn build_hicon(rgba: &[u8], width: u32, height: u32) -> Option<HICON> {
    unsafe {
        let screen: HDC = 0 as HDC;
        let mut header: BITMAPV5HEADER = std::mem::zeroed();
        header.bV5Size = std::mem::size_of::<BITMAPV5HEADER>() as u32;
        header.bV5Width = width as i32;
        header.bV5Height = -(height as i32); // top-down
        header.bV5Planes = 1;
        header.bV5BitCount = 32;
        header.bV5Compression = BI_BITFIELDS;
        header.bV5RedMask = 0x00ff_0000;
        header.bV5GreenMask = 0x0000_ff00;
        header.bV5BlueMask = 0x0000_00ff;
        header.bV5AlphaMask = 0xff00_0000;

        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let colour: HBITMAP = CreateDIBSection(
            screen,
            &header as *const _ as *const _,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if colour.is_null() || bits.is_null() {
            return None;
        }

        // GPUI wants premultiplied alpha in BGRA order.
        let target = std::slice::from_raw_parts_mut(bits as *mut u8, rgba.len());
        let (sources, _) = rgba.as_chunks::<4>();
        let (destinations, _) = target.as_chunks_mut::<4>();
        for (source, destination) in sources.iter().zip(destinations.iter_mut()) {
            let (r, g, b, a) = (
                source[0] as u32,
                source[1] as u32,
                source[2] as u32,
                source[3] as u32,
            );
            let scale = |c: u32| ((c * a) / 255) as u8;
            destination[0] = scale(b);
            destination[1] = scale(g);
            destination[2] = scale(r);
            destination[3] = a as u8;
        }

        let mask: HBITMAP = CreateBitmap(width as i32, height as i32, 1, 1, std::ptr::null());
        if mask.is_null() {
            DeleteObject(colour);
            return None;
        }

        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: colour,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(colour);
        DeleteObject(mask);

        if icon.is_null() { None } else { Some(icon) }
    }
}

/// Frees an icon previously created by [uild_hicon]; exposed for tests.
///
/// # Safety
/// icon must be a live handle from uild_hicon that was never handed to a window.
pub unsafe fn destroy(icon: HICON) {
    if !icon.is_null() {
        unsafe { DestroyIcon(icon) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_square_and_fully_covered_by_the_background_shape() {
        let size = 32;
        let pixels = icon_rgba(size);
        assert_eq!(pixels.len(), (size * size * 4) as usize);

        // Centre is inside the accent frame's interior: dark background.
        let centre = ((size / 2 * size + size / 2) * 4) as usize;
        assert_eq!(
            (pixels[centre], pixels[centre + 1], pixels[centre + 2]),
            (BACKGROUND.0, BACKGROUND.1, BACKGROUND.2)
        );

        // Corners are transparent thanks to the rounded shape.
        let corner = 0usize;
        assert_eq!(pixels[corner + 3], 0);

        // The frame band is accent-coloured (one pixel above the inner edge).
        let frame = (size as f32 * 0.16).round() as usize;
        let band_y = frame.saturating_sub(1);
        let band = ((band_y * size as usize) + size as usize / 2) * 4;
        assert_eq!(
            (pixels[band], pixels[band + 1], pixels[band + 2]),
            (ACCENT.0, ACCENT.1, ACCENT.2),
            "expected the accent frame at y={band_y}"
        );
    }

    #[test]
    fn ico_has_a_valid_header_and_payload() {
        let size = 32u32;
        let pixels = icon_rgba(size);
        let ico = to_ico(&pixels, size);

        // ICONDIR: reserved 0, type 1, one image.
        assert_eq!(&ico[0..2], &0u16.to_le_bytes());
        assert_eq!(&ico[2..4], &1u16.to_le_bytes());
        assert_eq!(&ico[4..6], &1u16.to_le_bytes());

        // ICONDIRENTRY: 32x32, 32bpp, offset 22, length matches the file.
        assert_eq!(ico[6], 32);
        assert_eq!(ico[7], 32);
        assert_eq!(&ico[10..12], &1u16.to_le_bytes()); // planes
        assert_eq!(&ico[12..14], &32u16.to_le_bytes()); // bits per pixel
        let payload = u32::from_le_bytes([ico[14], ico[15], ico[16], ico[17]]) as usize;
        assert_eq!(&ico[18..22], &22u32.to_le_bytes());
        assert_eq!(22 + payload, ico.len());
        assert_eq!(payload, 40 + (32 * 32 * 4) + (32 * 4));

        // BITMAPINFOHEADER: width 32, height doubled.
        assert_eq!(&ico[22..26], &40u32.to_le_bytes());
        assert_eq!(&ico[26..30], &32i32.to_le_bytes());
        assert_eq!(&ico[30..34], &64i32.to_le_bytes());

        // First XOR pixel is the bottom-left corner of the icon, in BGRA order.
        let first = 22 + 40;
        let source = ((size as usize - 1) * size as usize) * 4;
        assert_eq!(ico[first], pixels[source + 2]);
        assert_eq!(ico[first + 1], pixels[source + 1]);
        assert_eq!(ico[first + 2], pixels[source]);
        assert_eq!(ico[first + 3], pixels[source + 3]);
    }

    #[test]
    fn every_size_is_rendered_without_panicking() {
        for size in [8, 16, 24, 32, 48, 64, 256] {
            let pixels = icon_rgba(size);
            assert_eq!(pixels.len(), (size * size * 4) as usize);
            assert!(pixels.chunks_exact(4).any(|p| p[3] > 0));
        }
    }

    #[test]
    fn hicon_can_be_built_and_destroyed() {
        let size = 32;
        let pixels = icon_rgba(size);
        let icon = build_hicon(&pixels, size, size).expect("icon created");
        unsafe { destroy(icon) };
    }
}
