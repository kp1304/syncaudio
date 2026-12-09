<p align="center"><img src="assets/logo-256.png" width="128" alt="SyncAudio logo"></p>

# SyncAudio

Play your Windows PC's sound on several outputs at once (speakers, monitors,
headphones, and phones, tablets or computers over Wi-Fi) with everything kept
in sync. The PC running SyncAudio is the **host**; every other device is a
speaker and, if you allow it, a remote control.

## Install (on the host PC)

1. Run `syncaudio.exe`. A browser tab opens with the SyncAudio page.
2. Under **Networks**, click **Install on this PC** (or run
   `syncaudio.exe --install`). This:
   - copies SyncAudio to `%LOCALAPPDATA%\Programs\SyncAudio`
   - adds a Start menu shortcut and starts it with Windows
   - adds it to **Settings › Apps**, where you can uninstall it
   - asks Windows once to allow it through the firewall on **private** networks

No administrator rights are needed apart from that one firewall prompt.

**Uninstall:** Settings › Apps › SyncAudio › Uninstall (or
`syncaudio.exe --uninstall`). This also removes its firewall rules,
shortcut and settings. If you never installed it and just delete the file,
click **Remove firewall rules** on the page first.

## Listen on another device

1. On the host page, under **Networks**, open the link shown on a green card
   (for example `http://192.168.1.20:8787`) on your phone, tablet or laptop.
2. Press **Play here**. Keep the page open; the screen stays on by itself.
   Use **Pop out** to keep listening while using other apps. On iPhone, turn
   the silent switch off.

**Networks** are cards: green means devices can reach the host there, red
means something blocks them (usually the firewall: click **Allow through
Windows Firewall**), yellow means it's still checking, and dark means it's
switched off. Real connections (Wi-Fi, Ethernet) are on by default. VPNs and
tunnels (ZeroTier and others) are off until you switch them on.

## Remote control

Under **Remote control** on the host you choose who may change settings and
use play/pause/next:

- **All devices**: anyone who can open the page.
- **Approved devices**: only the devices you pick. Each device that opens the
  page shows up as a card. Click it to allow (green) or block (red). Use
  **Rename** to give phones a proper name (browsers can't read it).
- **Listen only**: other devices can only play.

**Playing on the host** shows a small player for every app or browser tab
that tells Windows what it's playing, with its own ⏮ ⏯ ⏭ buttons. On a phone
that is playing and allowed to control, the lock-screen and headphone buttons
work these players too.

## Sync and delay

- Everything plays at the same moment. To make that work over Wi-Fi, the host
  waits a short **delay** (adjusted automatically) before playing, so every
  device has its audio in time.
- **Far-away devices** (mobile data, a VPN from elsewhere) get their own,
  larger delay so they don't make the whole house wait. Turn on **Force sync**
  on such a device to keep it in sync with the room anyway. Everyone then
  waits for it, which can add more than 2 seconds.
- Use an output's **Delay** to line up speakers by ear: add delay to the ones
  you hear early.

## Smooth playback tips

- Put the host on **5 GHz Wi-Fi or a cable**. 2.4 GHz Wi-Fi is often too busy.
- Keep phones on the page. Background tabs may be paused by the phone.
- If you hear gaps, press **I heard a stutter** on that device, then open
  **Diagnostics** on the host: it shows what every device measured and can
  be downloaded as a report.

## Building from source

Requirements: Rust (stable) and the Visual Studio Build Tools with the
"Desktop development with C++" workload. CMake from the Build Tools must be on
`PATH`, because the Opus codec is built with it:

```powershell
$env:Path += ";$env:USERPROFILE\.cargo\bin;C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin"
cargo test --release
cargo build --release
```

The program is `target\release\syncaudio.exe`. Options:

| Option | Meaning |
| --- | --- |
| `--port N` | serve on port N (default 8787) |
| `--no-browser` | don't open the page on start |
| `--install` / `--uninstall` | install or uninstall for this user (`--quiet` skips the questions) |

Settings are saved next to the program in `settings.json` (audio) and
`control.json` (remote control).

## Layout

- `src/engine.rs`: capture, mixing, outputs, network mix and delay
- `src/sink.rs`: one output device: buffering and drift correction
- `src/net.rs`: network packets, Opus, automatic delay rules
- `src/web.rs`: web page and API
- `src/serve.rs`, `src/netif.rs`, `src/firewall.rs`: networks and firewall
- `src/control.rs`: remote control permissions
- `src/media.rs`: what the host is playing, and play/pause/next
- `src/diag.rs`: stutter diagnostics
- `src/install.rs`: install and uninstall
- `web/`: the page (`index.html`), the Wi-Fi player (`listen.js`),
  diagnostics (`diag.html`) and the bundled Opus decoder (MIT, see
  `web/vendor/opus-decoder.LICENSE.txt`)

Not yet supported: hosts other than Windows; native phone apps.

## Support SyncAudio

SyncAudio is free and open source, and will stay that way. If it makes your
music sound better, you can support its development:

- GitHub Sponsors: *(link coming soon)*
- Ko-fi: https://ko-fi.com/dejunkyp

Donations are a thank-you, not a purchase: every feature is free for everyone.
Supporters who want to be named are listed below.

**Supporters:** *be the first!*

## License

SyncAudio is made by dejunkyp and released under the
[GNU General Public License v3.0 or later](LICENSE). You may use, study, share
and change it; if you share a changed version, it must stay open source under
the same license. The libraries it uses are under permissive licenses (MIT,
Apache-2.0, BSD and similar), all compatible with the GPL.
