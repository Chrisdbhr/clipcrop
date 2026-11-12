//! Writes the code-drawn app icon as `.ico` (for the Windows resource and the installer) or `.png`
//! (for the README), so no binary artwork has to be kept in sync by hand.
//!
//! Usage: `cargo run --example write-icon -- ../tauri/icons/icon.ico 256`
//!        `cargo run --example write-icon -- ../docs/logo.png 256`

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "icon.ico".to_string());
    let size: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(256);

    let pixels = clipcrop_core::icon::icon_rgba(size);

    if let Some(parent) = std::path::Path::new(&path).parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }

    let result = if path.to_ascii_lowercase().ends_with(".png") {
        write_png(&path, &pixels, size)
    } else {
        std::fs::write(&path, clipcrop_core::icon::to_ico(&pixels, size)).map_err(|e| e.to_string())
    };

    match result {
        Ok(()) => println!("wrote {path} ({size}x{size})"),
        Err(err) => {
            eprintln!("could not write {path}: {err}");
            std::process::exit(1);
        }
    }
}

fn write_png(path: &str, pixels: &[u8], size: u32) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(pixels))
        .map_err(|e| e.to_string())
}
