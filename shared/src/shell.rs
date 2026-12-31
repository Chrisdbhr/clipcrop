//! Right-click verb for video files, per user (HKCU): no admin rights, no association changes.

use windows_registry::CURRENT_USER;

/// Registry key name of the verb, also the shell verb id.
pub const VERB_KEY: &str = "ClipCrop";

/// ProgID used for the "Open with" entry, so Windows can list ClipCrop as a handler.
pub const PROG_ID: &str = "ClipCrop.Video";

/// Friendly name shown in the Windows "Open with" list.
pub const APP_NAME: &str = "ClipCrop";

/// Menu text used when the registry does not already carry one.
pub const MENU_TEXT: &str = "Editar com ClipCrop";

/// Per-user class root.
pub const DEFAULT_ROOT: &str = r"Software\Classes";

/// Extensions registered explicitly, so the verb shows even when Windows has no handler.
pub const EXTENSIONS: [&str; 7] = [".mp4", ".mov", ".mkv", ".webm", ".avi", ".m4v", ".ts"];

/// The perceived-type key, which covers every file Windows already classifies as video.
pub const PERCEIVED_TYPE: &str = "video";

/// Registry locations the verb is written to, relative to [`DEFAULT_ROOT`].
pub fn targets() -> Vec<String> {
    let mut out = vec![base(PERCEIVED_TYPE)];
    for ext in EXTENSIONS {
        out.push(base(ext));
    }
    out
}

fn base(extension_or_type: &str) -> String {
    format!(r"SystemFileAssociations\{extension_or_type}\shell\{VERB_KEY}")
}

/// Command line the verb runs. `%1` is the selected file, always quoted.
pub fn build_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

/// Writes the verb for every target. `root` exists so tests can work inside a throwaway key.
pub fn install(exe: &str, menu_text: &str, root: &str) -> Result<(), String> {
    let full = std::path::absolute(exe).map_err(|e| e.to_string())?;
    if !full.exists() {
        return Err(format!("ClipCrop executable not found: {}", full.display()));
    }
    let exe = full.to_string_lossy().into_owned();
    let command = build_command(&exe);
    let icon = format!("\"{exe}\",0");

    // 1. Right-click verb for the video perceived type and for each supported extension.
    for target in targets() {
        let verb = CURRENT_USER
            .create(format!(r"{root}\{target}"))
            .map_err(|e| e.to_string())?;
        verb.set_string("", menu_text).map_err(|e| e.to_string())?;
        verb.set_string("Icon", &icon).map_err(|e| e.to_string())?;

        let cmd = CURRENT_USER
            .create(format!(r"{root}\{target}\command"))
            .map_err(|e| e.to_string())?;
        cmd.set_string("", &command).map_err(|e| e.to_string())?;
    }

    // 2. "Open with" entry: a ProgID plus the Applications key, which is what the Windows
    //    picker reads. Nothing here changes the default handler — the user still chooses.
    let prog = CURRENT_USER
        .create(format!(r"{root}\{PROG_ID}"))
        .map_err(|e| e.to_string())?;
    prog.set_string("", APP_NAME).map_err(|e| e.to_string())?;
    prog.set_string("FriendlyTypeName", APP_NAME)
        .map_err(|e| e.to_string())?;
    let prog_icon = CURRENT_USER
        .create(format!(r"{root}\{PROG_ID}\DefaultIcon"))
        .map_err(|e| e.to_string())?;
    prog_icon.set_string("", &icon).map_err(|e| e.to_string())?;
    let prog_cmd = CURRENT_USER
        .create(format!(r"{root}\{PROG_ID}\shell\open\command"))
        .map_err(|e| e.to_string())?;
    prog_cmd
        .set_string("", &command)
        .map_err(|e| e.to_string())?;

    let app_key = CURRENT_USER
        .create(format!(r"{root}\Applications\{APP_NAME}.exe"))
        .map_err(|e| e.to_string())?;
    app_key
        .set_string("FriendlyAppName", APP_NAME)
        .map_err(|e| e.to_string())?;
    let app_icon = CURRENT_USER
        .create(format!(r"{root}\Applications\{APP_NAME}.exe\DefaultIcon"))
        .map_err(|e| e.to_string())?;
    app_icon.set_string("", &icon).map_err(|e| e.to_string())?;
    let app_cmd = CURRENT_USER
        .create(format!(
            r"{root}\Applications\{APP_NAME}.exe\shell\open\command"
        ))
        .map_err(|e| e.to_string())?;
    app_cmd
        .set_string("", &command)
        .map_err(|e| e.to_string())?;

    // SupportedTypes is what makes the app appear in "Open with" for those extensions.
    let supported = CURRENT_USER
        .create(format!(
            r"{root}\Applications\{APP_NAME}.exe\SupportedTypes"
        ))
        .map_err(|e| e.to_string())?;
    for ext in EXTENSIONS {
        supported.set_string(ext, "").map_err(|e| e.to_string())?;
    }

    // 3. Advertise the ProgID on each extension so the picker offers it.
    for ext in EXTENSIONS {
        let open_with = CURRENT_USER
            .create(format!(r"{root}\{ext}\OpenWithProgids"))
            .map_err(|e| e.to_string())?;
        open_with
            .set_string(PROG_ID, "")
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

/// Removes the verb from every target. Safe when nothing is installed.
pub fn uninstall(root: &str) -> Result<(), String> {
    for target in targets() {
        let path = format!(r"{root}\{target}");
        if CURRENT_USER.open(&path).is_err() {
            continue; // already gone
        }
        CURRENT_USER.remove_tree(path).map_err(|e| e.to_string())?;
    }

    for path in [
        format!(r"{root}\{PROG_ID}"),
        format!(r"{root}\Applications\{APP_NAME}.exe"),
    ] {
        if CURRENT_USER.open(&path).is_ok() {
            CURRENT_USER.remove_tree(path).map_err(|e| e.to_string())?;
        }
    }

    // Only the ProgID value is ours; the OpenWithProgids key may hold other apps. `open` is
    // read-only, so this needs an explicitly writable handle.
    for ext in EXTENSIONS {
        let path = format!(r"{root}\{ext}\OpenWithProgids");
        if let Ok(key) = CURRENT_USER.options().write().open(&path) {
            let _ = key.remove_value(PROG_ID);
        }
    }

    Ok(())
}

/// True when every target has a command registered.
pub fn is_installed(root: &str) -> bool {
    targets()
        .iter()
        .all(|target| registered_command_in(target, root).is_some_and(|c| !c.trim().is_empty()))
}

/// Command currently registered for the perceived video type, or None.
pub fn registered_command(root: &str) -> Option<String> {
    registered_command_in(&base(PERCEIVED_TYPE), root)
}

/// Executable the registered command launches, parsed out of `"<exe>" "%1"`.
pub fn registered_exe(root: &str) -> Option<String> {
    registered_command(root).and_then(|command| command_exe(&command))
}

fn command_exe(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = &rest[..end];
        return (!path.is_empty()).then(|| path.to_string());
    }
    // An unquoted command ends at the first space, which is the file argument.
    let path = trimmed.split(' ').next().unwrap_or("");
    (!path.is_empty()).then(|| path.to_string())
}

fn same_exe(a: &str, b: &str) -> bool {
    let trim = |s: &str| s.trim_end_matches(['\\', '/']).to_string();
    trim(a).eq_ignore_ascii_case(&trim(b))
}

/// Repoints an installed verb at `exe`, keeping the menu text it already has.
///
/// Windows stores the exe path that existed at install time, so a newer build — a downloaded
/// release or a fresh local build — would leave Explorer launching the old copy. Every start
/// calls this. It never installs the verb: with nothing registered it is a no-op, and the
/// settings checkbox stays the only way to turn the entry on.
///
/// Returns the path that was replaced, or `None` when the verb already pointed at `exe`.
pub fn repair(exe: &str, root: &str) -> Result<Option<String>, String> {
    let Some(registered) = registered_exe(root) else {
        return Ok(None);
    };
    let full = std::path::absolute(exe).map_err(|e| e.to_string())?;
    let full_text = full.to_string_lossy().into_owned();
    if same_exe(&registered, &full_text) {
        return Ok(None);
    }

    let menu_text = CURRENT_USER
        .open(format!(r"{root}\{}", base(PERCEIVED_TYPE)))
        .ok()
        .and_then(|key| key.get_string("").ok())
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| MENU_TEXT.to_string());
    install(&full_text, &menu_text, root)?;
    Ok(Some(registered))
}

fn registered_command_in(target: &str, root: &str) -> Option<String> {
    CURRENT_USER
        .open(format!(r"{root}\{target}\command"))
        .ok()
        .and_then(|key| key.get_string("").ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempRoot {
        root: String,
        dir: std::path::PathBuf,
        exe: String,
    }

    impl TempRoot {
        fn new() -> Self {
            let id = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let dir = std::env::temp_dir().join(format!("clipcrop-shell-{id}"));
            std::fs::create_dir_all(&dir).unwrap();
            let exe = dir.join("ClipCrop com espaço.exe");
            std::fs::write(&exe, b"").unwrap();
            Self {
                root: format!(r"Software\ClipCropTests\{id}"),
                exe: exe.to_string_lossy().into_owned(),
                dir,
            }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = uninstall(&self.root);
            let _ = CURRENT_USER.remove_tree(&self.root);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn command_quotes_exe_and_selected_file() {
        assert_eq!(
            build_command(r"C:\Program Files\ClipCrop\ClipCrop.exe"),
            r#""C:\Program Files\ClipCrop\ClipCrop.exe" "%1""#
        );
    }

    #[test]
    fn install_writes_menu_text_icon_and_command_everywhere() {
        let t = TempRoot::new();
        install(&t.exe, "Editar com ClipCrop", &t.root).expect("installed");

        assert!(is_installed(&t.root));
        assert_eq!(
            registered_command(&t.root).as_deref(),
            Some(build_command(&t.exe).as_str())
        );

        for target in targets() {
            let verb = CURRENT_USER
                .open(format!(r"{}\{target}", t.root))
                .expect("verb key");
            assert_eq!(verb.get_string("").unwrap(), "Editar com ClipCrop");
            assert_eq!(verb.get_string("Icon").unwrap(), format!("\"{}\",0", t.exe));

            let cmd = CURRENT_USER
                .open(format!(r"{}\{target}\command", t.root))
                .expect("command key");
            assert_eq!(cmd.get_string("").unwrap(), build_command(&t.exe));
        }
    }

    #[test]
    fn targets_cover_the_video_type_and_every_extension() {
        let targets = targets();
        assert!(targets.contains(&format!(r"SystemFileAssociations\video\shell\{VERB_KEY}")));
        for ext in EXTENSIONS {
            assert!(targets.contains(&format!(r"SystemFileAssociations\{ext}\shell\{VERB_KEY}")));
        }
        assert_eq!(targets.len(), EXTENSIONS.len() + 1);
    }

    #[test]
    fn install_registers_the_open_with_entry() {
        let t = TempRoot::new();
        install(&t.exe, "Editar com ClipCrop", &t.root).expect("installed");

        // ProgID with an open command.
        let prog = CURRENT_USER
            .open(format!(r"{}\{PROG_ID}", t.root))
            .expect("progid key");
        assert_eq!(prog.get_string("").unwrap(), APP_NAME);

        let prog_cmd = CURRENT_USER
            .open(format!(r"{}\{PROG_ID}\shell\open\command", t.root))
            .expect("progid command");
        assert_eq!(prog_cmd.get_string("").unwrap(), build_command(&t.exe));

        // Applications key: what the Windows picker lists.
        let app = CURRENT_USER
            .open(format!(r"{}\Applications\{APP_NAME}.exe", t.root))
            .expect("applications key");
        assert_eq!(app.get_string("FriendlyAppName").unwrap(), APP_NAME);

        let app_cmd = CURRENT_USER
            .open(format!(
                r"{}\Applications\{APP_NAME}.exe\shell\open\command",
                t.root
            ))
            .expect("applications command");
        assert_eq!(app_cmd.get_string("").unwrap(), build_command(&t.exe));

        // SupportedTypes advertises the extensions.
        for ext in EXTENSIONS {
            let supported = CURRENT_USER
                .open(format!(
                    r"{}\Applications\{APP_NAME}.exe\SupportedTypes",
                    t.root
                ))
                .expect("supported types");
            assert!(supported.get_string(ext).is_ok(), "{ext} missing");
        }

        // And the ProgID is advertised on each extension.
        for ext in EXTENSIONS {
            let open_with = CURRENT_USER
                .open(format!(r"{}\{ext}\OpenWithProgids", t.root))
                .expect("open with progids");
            let names: Vec<String> = open_with
                .values()
                .expect("values")
                .map(|(name, _)| name)
                .collect();
            assert!(
                names.contains(&PROG_ID.to_string()),
                "{ext} missing progid: {names:?}"
            );
        }
    }

    #[test]
    fn uninstall_removes_the_open_with_entry_but_keeps_other_apps() {
        let t = TempRoot::new();

        // Another app's ProgID on the same key must survive our uninstall.
        let other = CURRENT_USER
            .create(format!(r"{}\.mp4\OpenWithProgids", t.root))
            .expect("other progid");
        other.set_string("SomeOther.App", "").unwrap();

        install(&t.exe, "Editar com ClipCrop", &t.root).expect("installed");
        uninstall(&t.root).expect("uninstalled");

        assert!(CURRENT_USER.open(format!(r"{}\{PROG_ID}", t.root)).is_err());
        assert!(
            CURRENT_USER
                .open(format!(r"{}\Applications\{APP_NAME}.exe", t.root))
                .is_err()
        );

        let open_with = CURRENT_USER
            .open(format!(r"{}\.mp4\OpenWithProgids", t.root))
            .expect("open with key survives");
        let names: Vec<String> = open_with
            .values()
            .expect("values")
            .map(|(name, _)| name)
            .collect();
        assert!(
            !names.contains(&PROG_ID.to_string()),
            "our progid must be gone"
        );
        assert!(
            names.contains(&"SomeOther.App".to_string()),
            "other app must stay, got {names:?}"
        );
    }

    #[test]
    fn uninstall_removes_everything_and_is_repeatable() {
        let t = TempRoot::new();
        install(&t.exe, "Editar com ClipCrop", &t.root).expect("installed");

        uninstall(&t.root).expect("first uninstall");
        assert!(!is_installed(&t.root));
        assert_eq!(registered_command(&t.root), None);

        uninstall(&t.root).expect("second uninstall is a no-op");
    }

    #[test]
    fn install_rejects_a_missing_executable() {
        let t = TempRoot::new();
        let ghost = t.dir.join("does-not-exist.exe");
        assert!(install(&ghost.to_string_lossy(), "x", &t.root).is_err());
        assert!(!is_installed(&t.root));
    }

    #[test]
    fn registered_exe_reads_the_path_out_of_the_command() {
        assert_eq!(
            command_exe(r#""C:\Program Files\ClipCrop\ClipCrop.exe" "%1""#).as_deref(),
            Some(r"C:\Program Files\ClipCrop\ClipCrop.exe")
        );
        assert_eq!(
            command_exe(r#"C:\ClipCrop.exe "%1""#).as_deref(),
            Some(r"C:\ClipCrop.exe")
        );
        assert_eq!(command_exe(""), None);
    }

    #[test]
    fn repair_repoints_every_target_at_the_newer_build() {
        let t = TempRoot::new();
        install(&t.exe, "Editar com ClipCrop", &t.root).expect("installed");

        let newer = t.dir.join("ClipCrop 1.1.1.exe");
        std::fs::write(&newer, b"").unwrap();
        let newer_text = newer.to_string_lossy().into_owned();

        let previous = repair(&newer_text, &t.root).expect("repaired");
        assert_eq!(previous.as_deref(), Some(t.exe.as_str()));
        assert_eq!(
            registered_command(&t.root).as_deref(),
            Some(build_command(&newer_text).as_str())
        );

        // The extension targets follow too, and the menu text survives the rewrite.
        let verb = CURRENT_USER
            .open(format!(r"{}\{}", t.root, base(EXTENSIONS[0])))
            .expect("verb key");
        assert_eq!(verb.get_string("").unwrap(), "Editar com ClipCrop");
        let cmd = CURRENT_USER
            .open(format!(r"{}\{}\command", t.root, base(EXTENSIONS[0])))
            .expect("command key");
        assert_eq!(cmd.get_string("").unwrap(), build_command(&newer_text));

        // Running the same build again changes nothing.
        assert_eq!(repair(&newer_text, &t.root).expect("second repair"), None);
    }

    #[test]
    fn repair_does_nothing_when_the_verb_is_not_installed() {
        let t = TempRoot::new();
        assert_eq!(repair(&t.exe, &t.root).expect("no-op"), None);
        assert!(!is_installed(&t.root));
        assert!(
            CURRENT_USER
                .open(format!(r"{}\{}", t.root, PROG_ID))
                .is_err()
        );
    }
}
