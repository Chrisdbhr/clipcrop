//! Writes the code-drawn app icon as a `.ico`, so the Windows resource and the installer use the
//! same artwork that is generated at runtime — no binary asset to keep in sync.
//!
//! Usage: `cargo run --example write-icon -- ../tauri/icons/icon.ico [size]`

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "icon.ico".to_string());
    let size: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(256);

    let pixels = clipcrop_core::icon::icon_rgba(size);
    let ico = clipcrop_core::icon::to_ico(&pixels, size);

    if let Some(parent) = std::path::Path::new(&path).parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }

    match std::fs::write(&path, &ico) {
        Ok(()) => println!("wrote {path} ({size}x{size}, {} bytes)", ico.len()),
        Err(err) => {
            eprintln!("could not write {path}: {err}");
            std::process::exit(1);
        }
    }
}
