# Contributing to SyncAudio

Thanks for wanting to help! Bug reports, ideas and pull requests are all
welcome.

## Reporting bugs and ideas

Open an [issue](https://github.com/kp1304/syncaudio/issues/new/choose) and
pick **Bug report** or **Feature request**. For stutters or sync problems,
attach a **Diagnostics** report: press **I heard a stutter** on the device,
then open **Diagnostics** on the host and download the report.

Security problems: please don't open a public issue. See
[SECURITY.md](SECURITY.md).

## Where help is especially welcome

- **Linux host support** (audio capture and output on Linux)
- **Stutter and sync fixes**, especially on busy Wi-Fi
- Testing on devices and networks we haven't tried

## Building

See [Building from source](README.md#building-from-source) in the README
for the Windows host. The Android app is in `android/`: open it in Android
Studio, or run `gradlew assembleDebug` with JDK 17.

Release builds of the app are signed with a private key that isn't in the
repository; without it they fall back to the debug key, which is fine for
testing.

## Pull requests

1. Open an issue first for anything bigger than a small fix, so we can agree
   on the idea before you spend time on it.
2. Keep each pull request to one change.
3. Run `cargo test --release` and make sure it passes. Add tests for new
   logic where you can.
4. Try your change on real devices if it touches audio, sync or the network,
   and say in the pull request what you tested on.
5. Keep the page wording short and plain: SyncAudio is meant for people who
   aren't technical.

By submitting a pull request you agree that your contribution is released
under the project's license, the
[GNU General Public License v3.0 or later](LICENSE).

## Code layout

See [Layout](README.md#layout) in the README for what each source file does.
