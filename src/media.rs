//! The host's media controls: what's playing (title, artist, app) and
//! play/pause, next, previous, for whatever app Windows reports as playing
//! (Spotify, a browser tab, VLC…). Falls back to pressing the media keys
//! when no app reports itself.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    PlayPause,
    Play,
    Pause,
    Next,
    Previous,
}

/// One app that tells Windows what it's playing (Spotify, a browser, VLC…).
/// A browser counts once, for the tab Windows picked.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct MediaApp {
    /// Which player this is (Windows' app id, plus "#n" when one app has
    /// several, e.g. two browser tabs); used to pick it for the buttons.
    pub id: String,
    pub app: String,
    /// Where it comes from: "tab" (a browser tab), "app" (an installed app)
    /// or "other".
    pub kind: &'static str,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    /// The one Windows itself would control with the keyboard's media keys.
    pub current: bool,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct NowPlaying {
    /// Every app reporting media, the one Windows considers current first.
    pub apps: Vec<MediaApp>,
}

const BROWSERS: [&str; 7] = ["chrome", "msedge", "brave", "firefox", "opera", "vivaldi", "arc"];

/// Where a player comes from, from its Windows app id.
pub fn kind_of(id: &str) -> &'static str {
    let low = id.to_ascii_lowercase();
    if BROWSERS.iter().any(|b| low.contains(b)) {
        "tab"
    } else if low.ends_with(".exe") || low.contains('!') {
        "app"
    } else {
        "other"
    }
}

/// Friendlier app name from a Windows app id such as "Spotify.exe" or
/// "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic".
pub fn app_name(id: &str) -> String {
    let base = id.rsplit(['\\', '/']).next().unwrap_or(id);
    let base = base.split('!').next_back().unwrap_or(base);
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
    let known = [
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("brave", "Brave"),
        ("firefox", "Firefox"),
        ("opera", "Opera"),
        ("vlc", "VLC"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("itunes", "iTunes"),
        ("foobar2000", "foobar2000"),
        ("musicbee", "MusicBee"),
        ("tidal", "TIDAL"),
        ("deezer", "Deezer"),
    ];
    let low = base.to_ascii_lowercase();
    for (k, v) in known {
        if low.contains(k) {
            return v.to_string();
        }
    }
    let last = base.rsplit('.').next().unwrap_or(base);
    last.chars().take(40).collect()
}

#[cfg(windows)]
pub use imp::{action, now_playing};

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };

    fn manager() -> Option<Manager> {
        // WinRT needs COM on this thread; "already initialised" is fine.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        Manager::RequestAsync().ok()?.get().ok()
    }

    fn id_of(s: &Session) -> String {
        s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default()
    }

    /// Last title/artist each player reported: some apps blank them while
    /// paused, but the player should still say what it was playing.
    static LAST: parking_lot::Mutex<Option<std::collections::HashMap<String, (String, String)>>> = parking_lot::Mutex::new(None);

    fn describe(s: &Session, key: String, current: bool) -> MediaApp {
        let id = id_of(s);
        let mut a = MediaApp { app: app_name(&id), kind: kind_of(&id), id: key, current, ..Default::default() };
        if let Ok(p) = s.TryGetMediaPropertiesAsync().and_then(|x| x.get()) {
            a.title = p.Title().map(|h| h.to_string()).unwrap_or_default();
            a.artist = p.Artist().map(|h| h.to_string()).unwrap_or_default();
        }
        let mut last = LAST.lock();
        let last = last.get_or_insert_with(Default::default);
        if a.title.is_empty() {
            if let Some((t, ar)) = last.get(&a.id) {
                a.title = t.clone();
                a.artist = ar.clone();
            }
        } else {
            last.insert(a.id.clone(), (a.title.clone(), a.artist.clone()));
        }
        if let Ok(info) = s.GetPlaybackInfo() {
            a.playing = info.PlaybackStatus().ok() == Some(Status::Playing);
            if let Ok(c) = info.Controls() {
                a.can_play_pause = c.IsPlayPauseToggleEnabled().unwrap_or(false)
                    || c.IsPlayEnabled().unwrap_or(false)
                    || c.IsPauseEnabled().unwrap_or(false);
                a.can_next = c.IsNextEnabled().unwrap_or(false);
                a.can_previous = c.IsPreviousEnabled().unwrap_or(false);
            }
        }
        a
    }

    /// Every session with its key ("app id", or "app id#n" for the n-th
    /// one of the same app).
    fn sessions(m: &Manager) -> Vec<(String, Session)> {
        let mut count: std::collections::HashMap<String, usize> = Default::default();
        m.GetSessions()
            .map(|list| list.into_iter().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                let id = id_of(&s);
                let n = count.entry(id.clone()).or_default();
                let key = if *n == 0 { id.clone() } else { format!("{id}#{n}") };
                *n += 1;
                (key, s)
            })
            .collect()
    }

    pub fn now_playing() -> NowPlaying {
        let Some(m) = manager() else { return NowPlaying::default() };
        let cur = m.GetCurrentSession().ok();
        let list = sessions(&m);
        let mut apps: Vec<MediaApp> = list
            .iter()
            .map(|(k, s)| describe(s, k.clone(), cur.as_ref().is_some_and(|c| c == s)))
            .collect();
        // Players that closed are forgotten.
        if let Some(last) = LAST.lock().as_mut() {
            last.retain(|k, _| list.iter().any(|(key, _)| key == k));
        }
        apps.sort_by_key(|a| !a.current);
        NowPlaying { apps }
    }

    /// Press a button on `app` (Windows' id), or on the current app.
    pub fn action(a: Action, app: Option<&str>) -> anyhow::Result<()> {
        if let Some(m) = manager() {
            let s = match app {
                Some(id) => sessions(&m).into_iter().find(|(k, _)| k == id).map(|(_, s)| s),
                None => None,
            }
            .or_else(|| m.GetCurrentSession().ok());
            if let Some(s) = s {
                let r = match a {
                    Action::PlayPause => s.TryTogglePlayPauseAsync(),
                    Action::Play => s.TryPlayAsync(),
                    Action::Pause => s.TryPauseAsync(),
                    Action::Next => s.TrySkipNextAsync(),
                    Action::Previous => s.TrySkipPreviousAsync(),
                };
                if let Ok(true) = r.and_then(|op| op.get()) {
                    return Ok(());
                }
            }
        }
        // No app reported itself (or it refused): press the media key.
        let vk = match a {
            Action::PlayPause | Action::Play | Action::Pause => 0xB3, // VK_MEDIA_PLAY_PAUSE
            Action::Next => 0xB0,
            Action::Previous => 0xB1,
        };
        press(vk);
        Ok(())
    }

    fn press(vk: u16) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        };
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        let inputs = [key(KEYEVENTF_EXTENDEDKEY), key(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
        unsafe {
            SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }
}

#[cfg(not(windows))]
pub fn now_playing() -> NowPlaying {
    NowPlaying::default()
}

#[cfg(not(windows))]
pub fn action(_a: Action, _app: Option<&str>) -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("C:\\Program Files\\VideoLAN\\VLC\\vlc.exe"), "VLC");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("Some.Vendor.Player"), "Player");
        assert_eq!(kind_of("msedge.exe"), "tab");
        assert_eq!(kind_of("Spotify.exe"), "app");
        assert_eq!(kind_of("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "app");
        assert_eq!(kind_of("SomethingElse"), "other");
    }

    #[cfg(windows)]
    #[test]
    fn reading_now_playing_does_not_fail() {
        let _ = now_playing();
    }
}
