//! Notification-area (tray) icon: SyncAudio runs without a window. Click the
//! icon to open the page; right-click for Open / Quit.

use std::sync::atomic::{AtomicIsize, AtomicU16, Ordering};

static PORT: AtomicU16 = AtomicU16::new(8787);
/// The tray's hidden window, once it exists (0 = not yet).
static HWND_: AtomicIsize = AtomicIsize::new(0);

/// Pop up a Windows notification from the tray icon (any thread).
pub fn notify(title: &str, text: &str) {
    #[cfg(windows)]
    unsafe {
        imp::balloon(title, text)
    }
    #[cfg(not(windows))]
    let _ = (title, text);
}

/// Open the SyncAudio page in the default browser.
pub fn open_page(port: u16) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &format!("http://localhost:{port}")])
            .creation_flags(0x0800_0000) // no console window
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        // xdg-open picks the user's default browser; silence its chatter.
        let _ = std::process::Command::new("xdg-open")
            .arg(format!("http://localhost:{port}"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = port;
}

/// Show the tray icon (runs its own thread).
pub fn start(port: u16) {
    PORT.store(port, Ordering::Relaxed);
    #[cfg(windows)]
    let _ = std::thread::Builder::new().name("tray".into()).spawn(|| unsafe { imp::run() });
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    const ID_OPEN: usize = 1;
    const ID_QUIT: usize = 2;
    static mut TASKBAR_CREATED: u32 = 0;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn copy(dst: &mut [u16], s: &str) {
        let n = dst.len() - 1;
        for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(n)) {
            *d = c;
        }
    }

    unsafe fn add_icon(hwnd: HWND, greet: bool) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        // The app icon embedded by build.rs (resource 1), at the small-icon size.
        let (cx, cy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let own = LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR);
        nid.hIcon = if own.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { own as _ };
        copy(&mut nid.szTip, "SyncAudio — click to open, right-click to quit");
        if greet {
            nid.uFlags |= NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO;
            copy(&mut nid.szInfoTitle, "SyncAudio is running");
            copy(&mut nid.szInfo, "It keeps running here in the taskbar corner. Click the icon to open it, right-click to quit.");
        }
        Shell_NotifyIconW(NIM_ADD, &nid);
    }

    pub unsafe fn balloon(title: &str, text: &str) {
        let h = HWND_.load(Ordering::Relaxed);
        if h == 0 {
            return;
        }
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = h as HWND;
        nid.uID = 1;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        copy(&mut nid.szInfoTitle, title);
        copy(&mut nid.szInfo, text);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn remove_icon(hwnd: HWND) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe fn menu(hwnd: HWND) {
        let m = CreatePopupMenu();
        let (open, quit) = (w("Open SyncAudio"), w("Quit SyncAudio"));
        AppendMenuW(m, MF_STRING | MF_DEFAULT, ID_OPEN, open.as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, ID_QUIT, quit.as_ptr());
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        SetForegroundWindow(hwnd); // so the menu closes when clicking elsewhere
        let cmd = TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, 0, hwnd, null());
        DestroyMenu(m);
        match cmd as usize {
            ID_OPEN => open_page(PORT.load(Ordering::Relaxed)),
            ID_QUIT => {
                remove_icon(hwnd);
                std::process::exit(0);
            }
            _ => {}
        }
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_TRAY {
            match (lp & 0xffff) as u32 {
                WM_LBUTTONUP => open_page(PORT.load(Ordering::Relaxed)),
                WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
                _ => {}
            }
            return 0;
        }
        // Explorer restarted: put the icon back.
        if msg != 0 && msg == TASKBAR_CREATED {
            add_icon(hwnd, false);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    pub unsafe fn run() {
        let hinst = GetModuleHandleW(null());
        let cls = w("SyncAudioTray");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc_);
        wc.hInstance = hinst;
        wc.lpszClassName = cls.as_ptr();
        RegisterClassW(&wc);
        TASKBAR_CREATED = RegisterWindowMessageW(w("TaskbarCreated").as_ptr());
        // A hidden top-level window (message-only windows don't get
        // TaskbarCreated).
        let hwnd = CreateWindowExW(0, cls.as_ptr(), cls.as_ptr(), 0, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        if hwnd.is_null() {
            return;
        }
        add_icon(hwnd, true);
        HWND_.store(hwnd as isize, Ordering::Relaxed);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
