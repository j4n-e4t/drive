<p align="center"><img src="assets/icon.png" width="128" height="128" alt="Drive app icon"></p>

<h1 align="center">Drive</h1>

> [!WARNING]
> **This is an early alpha.** Expect bugs and issues.

> [!NOTE]
> **This app was built with AI.** AI coding agents (OpenAI Codex and Anthropic Claude) wrote most to all of the code. It has not had an independent code review.

<p align="center"><img src="assets/screenshots/accounts.png" width="760" alt="The Drive window with two accounts, storage usage, a sync conflict and recent activity"></p>

<p align="center">
  <img src="assets/screenshots/photo-sync.png" width="480" alt="Photo Sync window uploading a selection of photos">
  <img src="assets/screenshots/conflict.png" width="330" alt="Dialog for choosing which version of a conflicting file to keep">
</p>

<p align="center"><sub>Screenshots use made-up data.</sub></p>

A native Nextcloud drive for macOS and [Linux](#linux).

## Features

**Finder**
- Files appear in Finder and download when you open them
- Keep files and folders offline
- Create, edit, rename, move and delete, synced to Nextcloud
- Resolve conflicts: keep both versions, yours or the server's
- Multiple accounts, each with its own location

**Photo backup**
- One-way backup from Apple Photos, manual or every 15 minutes
- Filter by album, year, month, media type, favourites and hidden
- Live Photos, with optional HEIC to JPEG conversion
- Live Activity during manual syncs (macOS 27.3)
- Reset or rebuild the backup database

**App**
- Sign in through your browser (Nextcloud Login Flow v2)
- Menu bar icon, start at login
- Storage usage, pending changes and recent activity
- Built-in updates from GitHub releases, using [Sparkle](https://sparkle-project.org)

## Limitations

- No sharing links, and no push updates: remote changes are picked up by polling.
- HTTPS only.

## Build

Requires macOS 15 or later, Xcode and XcodeGen.

```sh
xcodegen generate
Tests/run.sh
open Drive.xcodeproj
```

To sign it, set your own `DEVELOPMENT_TEAM` and bundle IDs in `project.yml`.

## Linux

[`linux/`](linux) holds a port of the app to Rust. Files appear in a FUSE file system under `~/Drive` and download while programs read them: a video plays before it is complete. It has the same features as the macOS app, in a GTK window, with a tray icon and the `drivectl` command.

<p align="center"><img src="assets/screenshots/linux-accounts.png" width="760" alt="The Drive window on Linux with an account, storage usage, a sync conflict and recent activity"></p>

**Install**

Requires GTK 4.14, libadwaita 1.5, libheif 1.17 and FUSE 3, for example Ubuntu 24.04 or Debian 13, and [Rust](https://rustup.rs) 1.95 or later.

```sh
# Ubuntu and Debian
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libheif-dev libheif-plugin-libde265 fuse3
# Fedora (HEIC needs libheif-freeworld from RPM Fusion)
sudo dnf install gcc pkgconf gtk4-devel libadwaita-devel libheif-devel fuse3
# Arch
sudo pacman -S --needed base-devel gtk4 libadwaita libheif fuse3
```

```sh
linux/install.sh              # into ~/.local, for this user
linux/install.sh --uninstall
```

Then open Drive from your applications. For the commands in the context menu of GNOME Files, install `python3-nautilus` (Fedora and Arch: `nautilus-python`) and restart Files with `nautilus -q`. Dolphin shows them under Drive.

Without a desktop, `drivectl login cloud.example.com` connects an account and `drivectl help` lists the rest.

**Differences from macOS**

- Photo backup reads a folder, by default your pictures folder, because there is no Apple Photos. Its subfolders are the albums, and five stars mark a favourite.
- HEIC to JPEG conversion leaves out the HDR gain map.
- A notification shows the progress of manual photo syncs instead of a Live Activity.
- GNOME shows the tray icon only with the AppIndicator extension. The menu in the window has the same commands.
- File managers may need F5 to show changes that others made, and download pictures to draw previews.
- New and changed files get the time of the upload as their date.
- The file system has no symbolic links, hard links or permissions, because Nextcloud does not store them.
- Quitting the app leaves the files in place, `drivectl quit` takes them away.

**Test**

```sh
cd linux
cargo test
cargo run --bin drivectl -- provider   # in one terminal
cargo run --bin drive                  # in another
```

## Release

Raise `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in `project.yml`, commit, then run `scripts/release.sh notes.md`. It builds, notarizes and signs the update, and prints the command that publishes it. Every release needs its `appcast.xml`: installed copies read it from the latest release.

For Linux, raise `version` in `linux/Cargo.toml` to the same number and run `scripts/release-linux.sh notes.md` on the oldest system to support. It signs with the same key and prints the command that adds its two files to the release. Until a release has them, installed copies on Linux find no update.

## License

[MIT](LICENSE). Not affiliated with Nextcloud GmbH.
