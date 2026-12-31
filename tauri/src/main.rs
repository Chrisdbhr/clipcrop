//! ClipCrop — Tauri build. GUI by default, plus headless modes for diagnostics.

// Release builds are GUI-subsystem: no console window may appear when launched from Explorer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

use clipcrop_tauri::{run, selftest, write_icon};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Every mode does this, including the headless ones: that is how a freshly built release takes
    // over "Editar com ClipCrop" without opening a window or reinstalling.
    match clipcrop_tauri::repair_shell() {
        Ok(Some(previous)) => {
            eprintln!("Editar com ClipCrop now launches this build (was {previous})");
        }
        Ok(None) => {}
        Err(err) => eprintln!("could not repoint the Explorer entry: {err}"),
    }

    if args.iter().any(|a| a == "--write-icon") {
        let path = args
            .iter()
            .position(|a| a == "--write-icon")
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_else(|| "icons/icon.ico".into());
        return ExitCode::from(write_icon(&path) as u8);
    }

    if args.iter().any(|a| a == "--selftest") {
        let clip = args.iter().find(|a| !a.starts_with("--")).cloned();
        return ExitCode::from(selftest(clip) as u8);
    }

    if args.iter().any(|a| a == "--install-shell") || args.iter().any(|a| a == "--uninstall-shell")
    {
        let install = args.iter().any(|a| a == "--install-shell");
        return match clipcrop_tauri::set_shell(install) {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("shell setup failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    // `--uitest <clip>`: opens the window hidden, drives the real frontend, prints and exits.
    let uitest = args.iter().any(|a| a == "--uitest");
    let startup = args.iter().find(|a| !a.starts_with("--")).cloned();

    // A launcher may append its own diagnostic argument to every program it starts. Only a real
    // path opens a clip: anything else is ignored instead of failing on a file that is not a video.
    let startup = startup.filter(|arg| std::path::Path::new(arg).is_file());

    match run(uitest, startup) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
