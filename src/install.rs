//! Install / uninstall for the current Windows user, built into the program
//! (no separate installer needed):
//!
//! - `syncaudio.exe --install` copies the program to
//!   `%LOCALAPPDATA%\Programs\SyncAudio`, adds a Start menu shortcut, an entry
//!   in Windows Settings › Apps (so it can be uninstalled from there),
//!   optionally starts it with Windows, and allows it through Windows
//!   Firewall on private networks (one administrator prompt).
//! - `syncaudio.exe --uninstall` (what Settings › Apps runs) undoes all of
//!   that: stops SyncAudio, removes its firewall rules, shortcut, start-up
//!   entry and Apps entry, and deletes the folder (settings included).
//!
//! No administrator rights are needed except for the firewall prompt.

use std::path::{Path, PathBuf};

pub const APP_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SyncAudio";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Where the program is installed.
pub fn install_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("SyncAudio"))
}

/// Start menu shortcut.
pub fn shortcut_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs").join("SyncAudio.lnk"))
}

/// Is this copy the installed one?
pub fn is_installed_copy() -> bool {
    match (std::env::current_exe(), install_dir()) {
        (Ok(exe), Some(dir)) => exe.parent().is_some_and(|p| same_path(p, &dir)),
        _ => false,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

/// `reg.exe` arguments for the Settings › Apps entry.
pub fn app_entry_args(exe: &Path, dir: &Path, version: &str) -> Vec<Vec<String>> {
    let key = format!(r"HKCU\{APP_KEY}");
    let exe = exe.to_string_lossy();
    let val = |name: &str, kind: &str, data: String| {
        vec!["add".into(), key.clone(), "/v".into(), name.into(), "/t".into(), kind.into(), "/d".into(), data, "/f".into()]
    };
    vec![
        val("DisplayName", "REG_SZ", "SyncAudio".into()),
        val("DisplayVersion", "REG_SZ", version.into()),
        val("Publisher", "REG_SZ", "SyncAudio".into()),
        val("DisplayIcon", "REG_SZ", exe.to_string()),
        val("InstallLocation", "REG_SZ", dir.to_string_lossy().into()),
        val("UninstallString", "REG_SZ", format!("\"{exe}\" --uninstall")),
        val("QuietUninstallString", "REG_SZ", format!("\"{exe}\" --uninstall --quiet")),
        val("NoModify", "REG_DWORD", "1".into()),
        val("NoRepair", "REG_DWORD", "1".into()),
    ]
}

#[cfg(windows)]
pub use imp::{install, repair_leftovers, uninstall};

/// The program path in a registry value like `"C:\x\syncaudio.exe" --no-browser`.
pub fn quoted_path(value: &str) -> Option<PathBuf> {
    let start = value.find('"')? + 1;
    let end = start + value[start..].find('"')?;
    Some(PathBuf::from(&value[start..end]))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;

    fn ask(text: &str, yes_no: bool) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO};
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (t, c) = (w(text), w("SyncAudio"));
        // On top and in front: it's started from the web page, so it would
        // otherwise open behind the browser.
        let flags = MB_TOPMOST | MB_SETFOREGROUND | if yes_no { MB_YESNO | MB_ICONQUESTION } else { MB_OK | MB_ICONINFORMATION };
        unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags) == IDYES }
    }

    fn tell(text: &str) {
        ask(text, false);
    }

    fn run(cmd: &str, args: &[String]) -> bool {
        std::process::Command::new(cmd).args(args).creation_flags(NO_WINDOW).status().is_ok_and(|s| s.success())
    }

    fn reg(args: &[&str]) -> bool {
        run("reg", &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    /// Data of value `name` under `key` (HKCU), via `reg query`.
    fn reg_value(key: &str, name: &str) -> Option<String> {
        let out = std::process::Command::new("reg")
            .args(["query", &format!(r"HKCU\{key}"), "/v", name])
            .creation_flags(NO_WINDOW)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().find(|l| l.trim_start().starts_with(name))?;
        let i = line.find("REG_")?;
        Some(line[i..].split_once(char::is_whitespace)?.1.trim().to_string())
    }

    /// An earlier install whose folder was deleted by hand leaves a
    /// start-up entry and a Settings › Apps entry pointing at nothing:
    /// remove those (a real install is left alone).
    pub fn repair_leftovers() {
        let gone = |v: Option<String>| v.as_deref().and_then(quoted_path).is_some_and(|p| !p.exists());
        if gone(reg_value(RUN_KEY, "SyncAudio")) {
            reg(&["delete", &format!(r"HKCU\{RUN_KEY}"), "/v", "SyncAudio", "/f"]);
        }
        if gone(reg_value(APP_KEY, "UninstallString")) {
            reg(&["delete", &format!(r"HKCU\{APP_KEY}"), "/f"]);
        }
    }

    /// Other running copies of SyncAudio (they lock the files).
    fn stop_others() {
        let me = std::process::id();
        run("taskkill", &["/F".into(), "/FI".into(), format!("PID ne {me}"), "/IM".into(), "syncaudio.exe".into()]);
        std::thread::sleep(std::time::Duration::from_millis(800));
    }

    fn make_shortcut(lnk: &Path, exe: &Path) -> bool {
        let q = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Description='Share this PC''s sound to other devices, in sync';$s.Save()",
            q(lnk),
            q(exe),
            q(exe.parent().unwrap_or(exe))
        );
        run("powershell", &["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script])
    }

    pub fn install(quiet: bool) -> anyhow::Result<()> {
        let src = std::env::current_exe()?;
        let dir = install_dir().ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
        let exe = dir.join("syncaudio.exe");
        repair_leftovers();
        if !quiet
            && !ask(
                &format!(
                    "Install SyncAudio for this Windows user?\n\n\
                     • Program folder: {}\n\
                     • Start menu shortcut, and an entry in Settings › Apps to uninstall it\n\
                     • SyncAudio will start with Windows (you can turn that off in Task Manager › Startup)\n\
                     • Windows will then ask once to allow it through the firewall on private networks",
                    dir.display()
                ),
                true,
            )
        {
            return Ok(());
        }
        stop_others();
        std::fs::create_dir_all(&dir)?;
        if !same_path(src.parent().unwrap_or(&src), &dir) {
            std::fs::copy(&src, &exe)?;
            // Bring the settings along (only if the installed copy has none yet).
            for f in ["settings.json", "control.json"] {
                let from = src.with_file_name(f);
                let to = dir.join(f);
                if from.exists() && !to.exists() {
                    let _ = std::fs::copy(&from, &to);
                }
            }
        }
        if let Some(lnk) = shortcut_path() {
            make_shortcut(&lnk, &exe);
        }
        for args in app_entry_args(&exe, &dir, env!("CARGO_PKG_VERSION")) {
            run("reg", &args);
        }
        reg(&["add", &format!(r"HKCU\{RUN_KEY}"), "/v", "SyncAudio", "/t", "REG_SZ", "/d", &format!("\"{}\" --no-browser", exe.display()), "/f"]);
        let fw = crate::firewall::allow_program(&exe);
        let _ = std::process::Command::new(&exe).spawn();
        if !quiet {
            let fw_note = match fw {
                Ok(()) => "Other devices on private networks can connect.".to_string(),
                Err(e) => format!("The firewall wasn't changed ({e:#}). You can allow it later on the SyncAudio page."),
            };
            tell(&format!("SyncAudio is installed and running.\n\n{fw_note}\n\nUninstall it any time from Settings › Apps."));
        }
        Ok(())
    }

    pub fn uninstall(quiet: bool) -> anyhow::Result<()> {
        if !quiet
            && !ask(
                "Uninstall SyncAudio?\n\nThis stops it, removes its Windows Firewall rules (Windows asks you to approve), \
                 the Start menu shortcut and start-up entry, and deletes its folder including your settings.",
                true,
            )
        {
            return Ok(());
        }
        repair_leftovers();
        stop_others();
        let fw = crate::firewall::remove_all();
        if let Some(lnk) = shortcut_path() {
            let _ = std::fs::remove_file(lnk);
        }
        reg(&["delete", &format!(r"HKCU\{RUN_KEY}"), "/v", "SyncAudio", "/f"]);
        reg(&["delete", &format!(r"HKCU\{APP_KEY}"), "/f"]);
        // This program is running from the folder: delete it a moment after
        // we exit.
        if let Some(dir) = install_dir().filter(|d| d.exists()) {
            let d = dir.to_string_lossy().to_string();
            if !d.contains('"') {
                let _ = std::process::Command::new("cmd")
                    .args(["/c", &format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\"")])
                    .creation_flags(NO_WINDOW)
                    .spawn();
            }
        }
        if !quiet {
            match fw {
                Ok(()) => tell("SyncAudio was uninstalled."),
                Err(e) => tell(&format!(
                    "SyncAudio was uninstalled, but its firewall rules were not removed ({e:#}).\n\n\
                     To remove them: Windows Security › Firewall & network protection › Advanced settings › Inbound Rules, delete \"SyncAudio\"."
                )),
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn repair_leftovers() {}

#[cfg(not(windows))]
pub fn install(_quiet: bool) -> anyhow::Result<()> {
    anyhow::bail!("installing is only supported on Windows for now")
}

#[cfg(not(windows))]
pub fn uninstall(_quiet: bool) -> anyhow::Result<()> {
    anyhow::bail!("uninstalling is only supported on Windows for now")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_entry_points_at_the_uninstaller() {
        let exe = Path::new(r"C:\Users\A\AppData\Local\Programs\SyncAudio\syncaudio.exe");
        let args = app_entry_args(exe, exe.parent().unwrap(), "0.1.0");
        let find = |name: &str| args.iter().find(|a| a[3] == name).map(|a| a[7].clone()).unwrap();
        assert_eq!(find("UninstallString"), format!("\"{}\" --uninstall", exe.display()));
        assert_eq!(find("DisplayName"), "SyncAudio");
        assert!(args.iter().all(|a| a[1].starts_with(r"HKCU\") && a.last().unwrap() == "/f"));
    }

    #[test]
    fn reads_the_program_path_from_a_registry_value() {
        assert_eq!(quoted_path(r#""C:\A b\syncaudio.exe" --no-browser"#), Some(PathBuf::from(r"C:\A b\syncaudio.exe")));
        assert_eq!(quoted_path("no quotes"), None);
    }

    #[test]
    fn paths_compare_without_case_or_trailing_slash() {
        assert!(same_path(Path::new(r"C:\A\Programs\SyncAudio\"), Path::new(r"c:\a\programs\syncaudio")));
        assert!(!same_path(Path::new(r"C:\A"), Path::new(r"C:\B")));
    }
}
