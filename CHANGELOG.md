# Changelog

All notable changes to SyncAudio are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Contributing guide, security policy, and bug report and feature request
  forms on GitHub.

## [0.1.0] - 2026-12-12

First public release.

The Android app is signed with SyncAudio's own release key. The APK first
uploaded on release day was signed with a debug key and was replaced the same
day; if you installed that one, uninstall it once before installing this one.

### Added

- **Windows host:** plays the PC's sound on several outputs at once
  (speakers, HDMI TVs, monitors) with everything kept in sync.
- **Listen in the browser** on phones, tablets and computers over Wi-Fi:
  open the host's link and press **Play here**.
- **Android app:** a handy remote and extra speaker, with lock-screen
  controls and a **Hub** tab for the host's players and volume. Finds the
  host over Wi-Fi or cable.
- **Automatic delay** that adjusts to your Wi-Fi, a larger separate delay for
  far-away devices, and **Force sync** to keep them with the room anyway.
- **Align speakers automatically:** measures each speaker's lag and fixes it.
- **Drift correction** that keeps outputs in step during long sessions.
- **Several sources** mixed together.
- **Remote control** with per-device permissions (all devices, approved
  devices, or listen only), and play/pause/next for the apps playing on the
  host.
- **Networks** page showing which connections devices can use, with one-click
  firewall fixes and a **PC hotspot** button for listening without a router.
- **Install from the page** for the current user, with uninstall from
  Windows Settings, and a tray icon.
- **Diagnostics** with downloadable reports for stutters.
- Experimental microphone sync check, hidden behind **Show experimental
  features**.

[Unreleased]: https://github.com/kp1304/syncaudio/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/kp1304/syncaudio/releases/tag/v0.1.0
