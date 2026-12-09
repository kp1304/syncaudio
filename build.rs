//! Windows: embed the app icon (assets/syncaudio.ico) into the exe, so
//! Explorer, the taskbar, the Start menu and the tray icon all show it.

fn main() {
    println!("cargo:rerun-if-changed=assets/syncaudio.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe (Windows SDK) not found: the exe will have no icon");
        return;
    };
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("syncaudio.ico");
    let rc_file = out.join("app.rc");
    // Resource 1 is the icon the tray (and Windows) load.
    std::fs::write(&rc_file, format!("1 ICON \"{}\"\n", ico.display().to_string().replace('\\', "/"))).unwrap();
    let res = out.join("app.res");
    let ok = std::process::Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg(&rc_file)
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=rc.exe failed: the exe will have no icon");
    }
}

/// The newest rc.exe in the Windows 10/11 SDK.
fn find_rc() -> Option<std::path::PathBuf> {
    let arch = if cfg!(target_arch = "x86_64") { "x64" } else { "x86" };
    let base = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut vers: Vec<_> = std::fs::read_dir(base).ok()?.flatten().map(|e| e.path()).filter(|p| p.join(arch).join("rc.exe").exists()).collect();
    vers.sort();
    vers.pop().map(|p| p.join(arch).join("rc.exe"))
}
