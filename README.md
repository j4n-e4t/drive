<img src="assets/icon.png" width="64" height="64" alt="">

# Drive for Nextcloud

A native Nextcloud drive prototype for macOS 15 and later. The SwiftUI app manages accounts. A replicated File Provider extension serves Finder directly over HTTPS WebDAV. Each account gets a separate domain, Keychain item, metadata index and recent activity log. File Provider owns the local files, cache and pending edits.

**Use a disposable Nextcloud account for validation.** The extension performs real remote writes and deletes. The unsigned build and fixture checks do not establish end-to-end data safety.

## Build

Install Xcode and XcodeGen, then run these commands from the repository root.

```sh
xcodegen generate
Tests/run.sh
xcodebuild -project NCDrive.xcodeproj -scheme NCDrive CODE_SIGNING_ALLOWED=NO build
```

For Finder testing, open the generated project in Xcode. Both targets require valid Mac development signing, distinct bundle IDs and matching shared App Group and Keychain entitlements. Edit the team and bundle settings in `project.yml` and regenerate if needed. Install the signed app in Applications, launch it and enable its File Provider extension in System Settings if prompted.

Enter the Nextcloud installation URL, including any installation subpath, the account's user ID and an app password. Give each location a distinct name. The app probes the DAV root before saving credentials. Reconnect uses the same server, user and domain and replaces the credentials.

The server must accept the Nextcloud app password directly. Login redirects are rejected. Closing the window leaves Drive for Nextcloud in the menu bar. Use the cloud menu to reopen it, open a connected location in Finder or quit.

Online storage shows Nextcloud usage and quota. Local storage sums the logical sizes of downloaded files in the selected File Provider domain. This can differ from allocated APFS disk space. Measuring it does not open files.

## Photo Sync

Choose an account and open **Photo Sync**. **Sync Now** runs one backup. **Automatic photo sync** starts immediately and checks again 15 minutes after each run while the app is running. It is off by default for each account. Turning it off cancels the current run. **Stop** cancels only the current run. Closing the window leaves the app running in the menu bar.

The app requests Photos permission only when starting a backup. It reads originals from the accessible system library, including hidden items, bursts, videos and both parts of Live Photos. iCloud may download originals. Backups go directly to `Apple Photos/YYYY/MM` (UTC) or `Apple Photos/Undated`. Only one asset per account is staged at a time. The File Provider extension has no Photos entitlement.

This is a one-way backup. A per-account SQLite index skips completed assets and subsequent edits. Removing a photo from the library does not delete the backup. Removing an indexed backup in Finder deletes it from Nextcloud as usual and will not queue it for re-upload. On interrupted runs the app checks deterministic paths and file sizes, without comparing the entire contents. A different-sized existing file is reported and left untouched.

## Behaviour and limits

- Enumeration requests metadata with PROPFIND. Opening a file requests its contents into a File Provider temporary URL and checks size and ETag. Finder handles ordinary downloads and eviction. **Always Keep Offline** sets an eager content policy. Children inherit their parent policy unless pinned independently. **Allow Automatic Removal** clears an explicit pin.
- Every minute while the extension is running, it signals the working set. Refresh checks the root and revisits previously enumerated directories whose ETags changed. There is no push channel or guaranteed wake-up while macOS has suspended the extension. Remote cross-folder moves may be observed as deletion and rediscovery.
- Creates use If-None-Match, file changes use exact If-Match tags, and moves disable overwrite. For folders, SabreDAV only supports an existence check on MOVE and DELETE. Drive checks folder identity and version immediately beforehand. A concurrent change can still land between those requests. A freshly verified empty folder can be deleted after its last child changed the folder version. The server must honour these conditions and return strong ETags. Conflicting writes are reported as errors. There is no conflict-copy or merge UI. A successful write followed by a lost response can require manual reconciliation.
- File Provider owns pending file data and retries. The extension serializes requests per account and persists metadata and change anchors. It has no separate durable upload journal. The app displays macOS's limited pending set and the most recent 100 activity entries. The metadata index is stored as a single JSON file, suitable for prototype-sized accounts.
- Open in Nextcloud and Copy Sharing Link are not implemented. The app does not create public shares.

## Signed integration checks still required

1. Register two test accounts with overlapping filenames. Confirm independent locations, credentials, file IDs and activity. Quit the app and continue using Finder.
2. Trace DAV methods while browsing, opening and evicting a file. Confirm browsing needs no GET, eviction sends no DELETE and a dirty file cannot be evicted.
3. Pin a nested folder, add a file from another client, wait for refresh and disconnect the network. Verify both old and new files after restarting Finder and the Mac.
4. Exercise create, edit, move, rename and delete against disposable files. Race an offline edit with another client's save. Check both versions before retrying. Interrupt an upload, restart and inspect pending items.
5. Check authenticated DAV with an app password, including credential rotation and denied requests. Remove one test account and verify downloaded data is preserved and the other account is unaffected.
