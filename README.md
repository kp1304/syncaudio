<p align="center"><img src="assets/logo-256.png" width="128" alt="SyncAudio logo"></p>

<h1 align="center">SyncAudio</h1>

<p align="center">
  <b>Play your PC's sound on several speakers, TVs and phones at once, in sync.</b>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License: GPL-3.0-or-later"></a>
  <img src="https://img.shields.io/badge/host-Windows-0078D6" alt="Host: Windows">
  <img src="https://img.shields.io/badge/listen-browser%20%7C%20Android-3DDC84" alt="Listen: browser or Android">
  <img src="https://img.shields.io/badge/made%20with-Rust-orange" alt="Made with Rust">
  <img src="https://img.shields.io/badge/built%20with-Claude-D97757" alt="Built with Claude">
  <a href="https://ko-fi.com/dejunkyp"><img src="https://img.shields.io/badge/support-Ko--fi-FF5E5B" alt="Support on Ko-fi"></a>
  <a href="https://dejunkyp.com"><img src="https://img.shields.io/badge/website-dejunkyp.com-8B5CF6" alt="Website: dejunkyp.com"></a>
</p>

<p align="center"><img src="docs/images/01-dashboard.png" alt="SyncAudio dashboard" width="900"></p>

Play your Windows PC's sound on several outputs at once (speakers, monitors,
and phones, tablets or computers over Wi-Fi) with everything kept
in sync. The PC running SyncAudio is the **host**; every other device is a
speaker and, if you allow it, a remote control.

> [!NOTE]
> SyncAudio runs on **Windows** for now. Linux support is planned. macOS and
> an iPhone app may follow if time allows: Apple apps take a lot of tinkering
> and money to publish, and I'm working on other projects too. For now, you
> can still use a Mac, iPhone or Linux device to listen through the browser.

## Why SyncAudio?

- **Surround yourself with sound.** Play the same song on several speakers
  around a room, without buying a matching multi-speaker system.
- **Use what you already have.** Old phones, tablets, laptops and the TV
  become speakers. No new hardware, no app store accounts.
- **No echo between speakers.** Speakers within earshot of your PC's
  microphone can be lined up so they play at the same moment and sound like
  one system.
- **Mix and match any brand.** Play through wired and Bluetooth speakers at
  the same time, even when they come from different brands that would never
  pair together on their own.
- **Lines up your speakers for you.** Press **Align speakers automatically**
  and SyncAudio measures each speaker's lag and fixes it. No fiddling with
  delays by ear.
- **Stays in sync for hours.** Every device's clock runs a tiny bit fast or
  slow. SyncAudio keeps correcting this drift while it plays, so speakers
  don't slowly fall out of step during a long session.
- **Private and free.** It all stays on your own network: no cloud, no sign-up,
  no subscription.

> [!WARNING]
> **SyncAudio syncs audio, not video.** To keep every device in step, sound
> plays slightly later than it would normally (usually a fraction of a
> second). Music and podcasts are fine, but when watching videos the sound may
> lag behind the picture. Your video viewing may vary.
>
> **Headphones and headsets** can be used as outputs, but they are hard to
> line up with speakers without a good microphone. Your results may vary.

## Features

- **Many outputs, one sound:** speakers, HDMI TVs and Wi-Fi
  devices all play together.
- **Automatic sync:** the delay adjusts itself to your Wi-Fi, and
  **Align speakers automatically** lines up outputs for you.
- **Any device can listen:** open a link in a browser and press *Play here*,
  or use the Android app with lock-screen controls.
- **Remote control:** play, pause, skip and change volume from your phone,
  with per-device permissions.
- **Mix several sources** into one stream.
- **Works without a router:** turn the PC into a hotspot with one click.
- **Built-in diagnostics** when something stutters.
- **Free and open source**, no account, nothing leaves your network.

## Screenshots

| Now playing | Outputs | Networks |
| --- | --- | --- |
| <img src="docs/images/03-now-playing.png" width="280"> | <img src="docs/images/05-outputs.png" width="280"> | <img src="docs/images/07-networks.png" width="280"> |

| Remote control | Phone | Android app |
| --- | --- | --- |
| <img src="docs/images/08-remote-control.png" width="280"> | <img src="docs/images/10-phone-now-playing.png" width="200"> | <img src="docs/images/20-android-app-hub.png" width="200"> |

## Download

Get `syncaudio.exe` (Windows host) and the Android app from the
[**Releases page**](https://github.com/kp1304/syncaudio/releases/latest), or build them yourself (see *Building from source*).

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

### Android app

The Android app turns your phone into a handy remote and an extra speaker.
It finds the host on your network (Wi-Fi or cable), and its **Hub** tab lets
you play, pause, skip and change the host's volume from the couch. You can
also listen on the phone itself, with lock-screen controls while it plays in
the background.

## Remote control

Under **Remote control** on the host you choose who may change settings and
use play/pause/next:

- **All devices**: anyone who can open the web page.
- **Approved devices**: only the devices you pick. Each device that opens the
  page shows up as a card. Click it to allow (green) or block (red). Use
  **Rename** to give phones a proper name (browsers can't read it).
- **Listen only**: other devices can only play.

**Playing on the host** shows a small player for every app or browser tab
that tells Windows what it's playing, with its own ⏮ ⏯ ⏭ buttons. On a phone
that is playing and allowed to control, the lock-screen buttons work these
players too.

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
- If you hear gaps, press **I heard a stutter** on that device. For advanced
  users and contributors: **Diagnostics** on the host shows what every device
  measured and can be downloaded as a report. If you can read it and help find
  the cause, attaching it to a bug report is very welcome.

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

Not yet supported: Linux hosts (planned); macOS hosts and an iPhone app (maybe later).

## Contributing

Bug reports, ideas and pull requests are welcome. See
[CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem privately,
see [SECURITY.md](SECURITY.md).

## Support SyncAudio

SyncAudio is free and open source, and will stay that way. If it makes your
music sound better, you can support its development:

- Ko-fi: https://ko-fi.com/dejunkyp

Donations are a thank-you, not a purchase: every feature is free for everyone.
Supporters who want to be named are listed below.

**Supporters:** *be the first!*

## License

SyncAudio is an idea of [dejunkyp](https://dejunkyp.com), who designed and
tested it; the code was written with [Claude](https://claude.ai) (Anthropic).
It is released under the
[GNU General Public License v3.0 or later](LICENSE). You may use, study, share
and change it; if you share a changed version, it must stay open source under
the same license. The libraries it uses are under permissive licenses (MIT,
Apache-2.0, BSD and similar), all compatible with the GPL.

---

<p align="center">
  <a href="https://dejunkyp.com"><img src="docs/images/banner-1500x500.png" alt="DeJunKyP" width="450"></a><br>
  Made with ❤️ by <a href="https://dejunkyp.com">dejunkyp</a> and Claude · <a href="https://dejunkyp.com">dejunkyp.com</a>
</p>
