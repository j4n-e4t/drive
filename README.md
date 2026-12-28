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

A native Nextcloud drive for macOS.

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

## Release

Raise `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in `project.yml`, commit, then run `scripts/release.sh notes.md`. It builds, notarizes and signs the update, and prints the command that publishes it. Every release needs its `appcast.xml`: installed copies read it from the latest release.

## License

[MIT](LICENSE). Not affiliated with Nextcloud GmbH.
