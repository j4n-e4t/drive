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

Enter the Nextcloud address, including any installation subpath, and give each location a distinct name. **Sign In…** starts [Login Flow v2](https://docs.nextcloud.com/server/latest/developer_manual/client_apis/LoginFlow/index.html): you sign in with your default browser and Nextcloud creates an app password named “Drive for Nextcloud (macOS)”. The app polls for it for up to 20 minutes, asks the server for the user ID, which can differ from the login name, and probes the DAV root before saving anything. The sign-in addresses returned by the server must use HTTPS and the same host.

Reconnect keeps the server, user and domain and replaces the app password. It rejects a sign-in as another user. Removing or reconnecting an account deletes its old app password on the server if it came from the login flow. Accounts added earlier keep working with the app password you entered, and the app never deletes that one.

The server must accept the app password directly. Redirects are rejected. Closing the window leaves Drive for Nextcloud in the menu bar. Use the cloud menu to reopen it, open a connected location in Finder or quit.

Online storage shows Nextcloud usage and quota. Local storage sums the logical sizes of downloaded files in the selected File Provider domain. This can differ from allocated APFS disk space. Measuring it does not open files.

## Photo Sync

Choose an account and open **Photo Sync → Choose Folder**. Browse Nextcloud and optionally enter a new subfolder name. Changing destinations resets local backup history and disables automatic sync. Existing backups stay in place. **Sync Now** runs one backup. **Automatic photo sync** starts immediately and checks again 15 minutes after each run while the app is running. It is off by default for each account. Turning it off cancels the current run. On macOS 27.3 or later, **Sync Now** also shows a Live Activity in the menu bar, or in the Dynamic Island on Macs that have one, until the run ends. Automatic runs do not. Turn it off in System Settings → Menu Bar → Live Activities. **Stop** cancels only the current run. Photo Sync opens in its own window for each account. Closing it, or the main window, leaves the app and any running sync in the background.

Use **Allow Photos Access** to preview the selection without uploading. Select albums to include their combined contents once, then narrow the results by year, month, media type, favourites and hidden status. An empty album, year or month selection means all. Date filters use UTC and exclude undated items when active. These choices are saved per account and apply to both manual and automatic runs. Changing filters does not clear backup history.

Progress compares the current selection with the local backup index. A Live Photo counts once after all its originals are backed up. The count does not recheck remote files. Photos access covers the accessible system library, including hidden items by default, bursts, videos and both parts of Live Photos. iCloud may download originals. Backups go into `YYYY/MM` (UTC) or `Undated` under the selected folder. Only one asset per account is staged at a time. The File Provider extension has no Photos entitlement.

Removing an account forgets its credentials and removes its Finder domain. The local photo upload database (asset identifiers, remote paths and timestamps), destination and filters remain on this Mac. Connect to the same Nextcloud installation URL and user ID to resume with a new Finder name if desired. Automatic photo sync stays off until you enable it. If multiple mounts of the same account were removed, the most recently removed history is restored first. Clearing the app’s local data can erase this history.

**Convert HEIC photos to JPEG** is off by default and saved per account. When on, new uploads contain a JPEG at quality 0.9 in place of the HEIC original, with its size, orientation, colour profile, capture metadata and HDR gain map. Videos, including the Live Photo part, RAW and other formats are uploaded unchanged. Photos already backed up are not converted, and turning it off does not add originals for photos stored as JPEG. Because the size of a conversion can vary, an existing JPEG is matched by name only.

**Settings → Photo Sync Database** has two actions per account. **Rebuild** compares the whole accessible library with the backup folder by deterministic name and size and replaces the index in one transaction. It transfers no photos. It needs macOS 27 to read original sizes without downloading them. Without a known size an item stays unconfirmed, and the next sync checks it. **Reset** clears the index after a confirmation and turns off automatic sync. The destination, filters and all files stay.

This is a one-way backup. A per-account SQLite index skips completed assets and subsequent edits. Removing a photo from the library does not delete the backup. Removing an indexed backup in Finder deletes it from Nextcloud as usual and will not queue it for re-upload unless the index is reset or rebuilt. On interrupted runs the app checks deterministic paths and file sizes, without comparing the entire contents. A different-sized existing file is reported and left untouched.

## Behaviour and limits

- Enumeration requests metadata with PROPFIND. Opening a file requests its contents into a File Provider temporary URL and checks size and ETag. Finder handles ordinary downloads and eviction. **Always Keep Offline** sets an eager content policy. Children inherit their parent policy unless pinned independently. **Allow Automatic Removal** clears an explicit pin.
- Every minute while the extension is running, it signals the working set. Refresh checks the root and revisits previously enumerated directories whose ETags changed. There is no push channel or guaranteed wake-up while macOS has suspended the extension. Remote cross-folder moves may be observed as deletion and rediscovery.
- Creates use If-None-Match, file changes use exact If-Match tags, and moves disable overwrite. For folders, SabreDAV only supports an existence check on MOVE and DELETE. Drive checks folder identity and version immediately beforehand. A concurrent change can still land between those requests. A freshly verified empty folder can be deleted after its last child changed the folder version. The server must honour these conditions and return strong ETags. Nextcloud changes a folder's version with anything inside it, so folder versions never block a rename or move. Renames and moves apply to the current server item. If a name is taken, macOS renames one of the items. If a file was edited on both sides, **Pending changes → Resolve…** offers to keep both, keep this Mac's version or use the Nextcloud version. The choice applies only to the two versions shown. An edit to a file that was deleted on Nextcloud is uploaded again. **Try Again** retries other failed changes, as does starting the app. There is no merge UI. A successful write followed by a lost response can require manual reconciliation.
- File Provider owns pending file data and retries. The extension serializes requests per account and persists metadata and change anchors. It has no separate durable upload journal. The app displays macOS's limited pending set and the most recent 100 activity entries. The metadata index is stored as a single JSON file, suitable for prototype-sized accounts.
- Open in Nextcloud and Copy Sharing Link are not implemented. The app does not create public shares.

## Signed integration checks still required

1. Register two test accounts with overlapping filenames. Confirm independent locations, credentials, file IDs and activity. Quit the app and continue using Finder.
2. Trace DAV methods while browsing, opening and evicting a file. Confirm browsing needs no GET, eviction sends no DELETE and a dirty file cannot be evicted.
3. Pin a nested folder, add a file from another client, wait for refresh and disconnect the network. Verify both old and new files after restarting Finder and the Mac.
4. Exercise create, edit, move, rename and delete against disposable files. Race an offline edit with another client's save. Check both versions before retrying. Interrupt an upload, restart and inspect pending items.
5. Check authenticated DAV with an app password, including credential rotation and denied requests. Remove one test account and verify downloaded data is preserved and the other account is unaffected.
