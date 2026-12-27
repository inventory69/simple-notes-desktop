# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.18.1] - 2026-12-27

### Fixed

- With Markdown export on, a `#` in a note title can no longer delete the whole folder of Markdown files ([a821e9a](https://github.com/inventory69/simple-notes-desktop/commit/a821e9aeedcb8dd12b613244c86fe427382f99e5))
  - Renaming such a note or moving it to the trash hit the folder instead of the note's own file; the notes themselves were not affected
  - A Markdown file is now deleted only if it belongs to the note, and titles with `#` or `%` get the right file name
  - Thanks to [@philipp-volgger](https://github.com/philipp-volgger) for the report in [simple-notes-sync#211](https://github.com/inventory69/simple-notes-sync/issues/211)
- Update all your devices: older versions of this app, and of the Android app before v2.28.0-beta6, can still delete that folder ([a821e9a](https://github.com/inventory69/simple-notes-desktop/commit/a821e9aeedcb8dd12b613244c86fe427382f99e5))
- An upload that is cut off no longer turns into a conflict or a broken file ([87c05d3](https://github.com/inventory69/simple-notes-desktop/commit/87c05d33cfa38f04174b1438b4b36b5641e1f2bf), [bd4e997](https://github.com/inventory69/simple-notes-desktop/commit/bd4e9974f8921f84c9722f71839ddf2753eafa3a))
  - Some servers keep half of a file when the connection drops; the app now recognizes that rest as its own and uploads the file again
  - The lists of deleted notes and of folders, which all your devices share, are repaired as well
- A sync that could not upload a note or a picture is shown as failed instead of "Synced just now" ([34a7944](https://github.com/inventory69/simple-notes-desktop/commit/34a794498a67e2aeea2c6530186e8d123cd511c2))
  - The activity log names the note, and the next sync tries again
- Search finds notes in all folders from inside a folder too, and every match names its folder ([8388d2e](https://github.com/inventory69/simple-notes-desktop/commit/8388d2e1571edbb011d1ca9e0131ec7b95390ec6))
  - Reported in [#16](https://github.com/inventory69/simple-notes-desktop/issues/16)
- AppImage: Chinese, Japanese and Korean can be typed with fcitx5 and IBus on X11 too ([6854c89](https://github.com/inventory69/simple-notes-desktop/commit/6854c8952ff808398aeb1eb6606d10dbdb138955))
  - Reported in [#13](https://github.com/inventory69/simple-notes-desktop/issues/13)
- Image links that a note only shows as an example in code are left alone ([a736501](https://github.com/inventory69/simple-notes-desktop/commit/a736501db6b996b1dacc0057cc5fe9bfcdd8b3e5), [fed3d9f](https://github.com/inventory69/simple-notes-desktop/commit/fed3d9f23c55917d2c6bce5405c8b6d70c3c25e2), [4577ef3](https://github.com/inventory69/simple-notes-desktop/commit/4577ef33d5733e3faf69d2a669863cecc1c43dcc))
  - They no longer count as missing images when encryption is turned on, no longer get in the way when you change the size of a picture, and stay text when you copy the note

## [0.18.0] - 2026-12-23

### Added

- Sync folders that were end-to-end encrypted in the Android app can be unlocked and synced on this computer ([4255077](https://github.com/inventory69/simple-notes-desktop/commit/42550775da7669ce1dc8a237f13db0743afd2df1), [a5fcf6e](https://github.com/inventory69/simple-notes-desktop/commit/a5fcf6ef7a3d477e8e85730b42880cfda3b6342a))
  - Enter the passphrase or the recovery code once, from the notice in the note list or in the settings; notes, folders and images are then encrypted before they are uploaded
  - Changes made on this computer in the meantime are merged with those of the other devices; if the text of a note was changed on both sides, you decide
  - If the encryption file is missing on the server, sync pauses and asks instead of uploading readable notes
  - Requested by [@SilentCoderHere](https://github.com/SilentCoderHere) in [simple-notes-sync#9](https://github.com/inventory69/simple-notes-sync/issues/9)
- End-to-end encryption, a beta, can be turned on and off on this computer; phones need the Android app v2.28.0-beta3 or newer for it ([ba6e933](https://github.com/inventory69/simple-notes-desktop/commit/ba6e9337ae7f9514a3d1c4a51c47afe92a0e9a44), [b0e8665](https://github.com/inventory69/simple-notes-desktop/commit/b0e8665b3bf36c506eff8f82e060d04fb20e1977))
  - Notes, folders and images are copied encrypted and checked while you keep writing; after an interruption it continues by itself
  - Turning it off writes everything readable again before the encrypted copy is deleted
  - Markdown export is off in encrypted folders
  - Update all your devices first: Android v2.20.0 to v2.27.0 and desktop v0.15.0 to v0.17.0 pause the sync with an encrypted folder, older versions keep uploading readable notes
- Conflicts: both versions of a note can be compared side by side before you choose one ([959f399](https://github.com/inventory69/simple-notes-desktop/commit/959f399fe3e5f55d08f6818b059be1307626ec46))
  - Lines that differ are highlighted, and the choice can be made right there
- Narrow windows show either the list or the note, with a back button ([0dd6576](https://github.com/inventory69/simple-notes-desktop/commit/0dd6576858ac3185697a42254783ae37a70a11a3))
  - The settings do the same with the categories and their pages, and the formatting buttons get a second line where they do not fit
- Note cards, folders and menus work with the keyboard, and Escape goes back one step ([9210fd0](https://github.com/inventory69/simple-notes-desktop/commit/9210fd0fa602cb79fa1546e4ba335a1a63fdf91a), [e64ef5b](https://github.com/inventory69/simple-notes-desktop/commit/e64ef5bb82a2f81750351db49d69334375f0c1cc))
  - Arrow keys move through the list and Enter opens; on Linux the menu key and Shift+F10 open the menu of a folder or picture
- Notes in the archive and in the trash can be opened and restored from there ([fbdded0](https://github.com/inventory69/simple-notes-desktop/commit/fbdded06f8933b27582664ebf184ada5c046c7d1))
- New app icon, matching the Android app ([2a83988](https://github.com/inventory69/simple-notes-desktop/commit/2a83988bb5bfabe4f054aa1f49fd5944a3de242b))
- Release files carry a signed build provenance, so you can check that a download came from our public build ([3006e30](https://github.com/inventory69/simple-notes-desktop/commit/3006e30666731c9957e503ced343c7bb79480029))
  - The troubleshooting page explains why some antivirus engines flag the unsigned Windows setup and how to verify a file
- Checklists can be sorted by unchecked first, then A to Z, matching the Android app v2.28.0 ([f22d448](https://github.com/inventory69/simple-notes-desktop/commit/f22d44812be12d9d45a1806b48a3db83bcc4e3f6))
- On Linux, values for `WEBKIT_DISABLE_DMABUF_RENDERER` and `WEBKIT_DISABLE_COMPOSITING_MODE` set from outside are respected; setting both to 0 turns GPU rendering back on ([9af7504](https://github.com/inventory69/simple-notes-desktop/commit/9af75040079af539dc645561f110a7087a890c19))

### Changed

- New design, matching the Android app ([9210fd0](https://github.com/inventory69/simple-notes-desktop/commit/9210fd0fa602cb79fa1546e4ba335a1a63fdf91a), [fbdded0](https://github.com/inventory69/simple-notes-desktop/commit/fbdded06f8933b27582664ebf184ada5c046c7d1), [b6741e0](https://github.com/inventory69/simple-notes-desktop/commit/b6741e0abba7e04fa7fc66e382a96255a3756169))
  - Only notes and folders carry color; an open note has the color of its card, fading out behind the title
  - The toolbar is gone: search, sorting and the "+" button sit above the list, sync state, archive, trash and settings below it
  - An open note has one bar for formatting and actions, everything else is in the note menu; the text uses the normal font without line numbers, long titles wrap, and the last edit and the word count stand below them
  - All themes stay and get the new look
- Settings open in the window instead of a dialog and apply at once ([b6741e0](https://github.com/inventory69/simple-notes-desktop/commit/b6741e0abba7e04fa7fc66e382a96255a3756169))
  - The server and the sync folder change only with "Connect", once the server has answered
  - Themes are shown as small previews, and the changelog is a page there
- Conflicts, notes deleted on another device and failed saves are shown above the note instead of in a dialog ([fbdded0](https://github.com/inventory69/simple-notes-desktop/commit/fbdded06f8933b27582664ebf184ada5c046c7d1))
  - If a note cannot be saved, the app stays on it, so that no text is lost
- New notes start right away without asking for a title, and are stored once something is in them ([fbdded0](https://github.com/inventory69/simple-notes-desktop/commit/fbdded06f8933b27582664ebf184ada5c046c7d1))
- Dialogs have the focus on the safe choice, and a folder name that already exists is reported right there ([b6741e0](https://github.com/inventory69/simple-notes-desktop/commit/b6741e0abba7e04fa7fc66e382a96255a3756169))
- Errors are shown in plain words instead of technical messages ([763c745](https://github.com/inventory69/simple-notes-desktop/commit/763c7456d9836eab739a979aa3ee9542358067fa))

### Fixed

- Moving a note on one device and changing it on another no longer loses one of the changes ([1b1dc76](https://github.com/inventory69/simple-notes-desktop/commit/1b1dc769893e363f36021598c848571dbba3bb44))
  - If both happened before the devices synced, the note becomes a conflict and you decide
- Permanently deleting a note no longer deletes a change from another device that this app had not seen yet ([d09b36e](https://github.com/inventory69/simple-notes-desktop/commit/d09b36ef8b235e4648d3379fb14ad58647127fb6))
  - The note comes back with that change; if the server cannot be checked, the deletion waits for the next sync
- Folders no longer stop syncing on their own ([396fe37](https://github.com/inventory69/simple-notes-desktop/commit/396fe37713bc23b4f9273b589eeedba2741573f5), [3589c5c](https://github.com/inventory69/simple-notes-desktop/commit/3589c5c59f72da660f118ef0d2a28186972cf7dc))
  - Every start in offline mode marked all folders as local-only, and so did the first connection to a server; their notes never arrived there although the sync was reported as successful
  - Whether a folder was meant to stay local cannot be told apart afterwards, so the app asks once and offers to sync these folders
- Pictures in folders set to "Keep on this device" are no longer uploaded ([6948118](https://github.com/inventory69/simple-notes-desktop/commit/69481183fae321f6cdec7d0a6f740db38d1eceda), [d0cd316](https://github.com/inventory69/simple-notes-desktop/commit/d0cd31662c308b48d40c5744a0f84341b35aae33))
  - Pictures of such folders that are already on the server are removed there once no note on the server needs them; "Remove copies" now covers them too
- Large pictures are synced over slow connections too ([4488fc5](https://github.com/inventory69/simple-notes-desktop/commit/4488fc5f7b3eded2fbb74a08384c4f939831c468))
  - Every transfer was cut off after 30 seconds, so such a picture failed again with every sync; the time limit now grows with its size
- "Take notes along" to another server or sync folder also uploads the notes in folders ([3fd8d1c](https://github.com/inventory69/simple-notes-desktop/commit/3fd8d1cc1d0a99b20b1e54ac6aabbf0d200eca1f))
- Notes in folders with an "&" in the name are synced on every server ([aadfc39](https://github.com/inventory69/simple-notes-desktop/commit/aadfc39eed3551fd81cf0751013a874d552528f2))
- Folder names with umlauts are treated like in the Android app ([ff18e17](https://github.com/inventory69/simple-notes-desktop/commit/ff18e17aa9f6a0f385a973a0fe04cdbb2b1a79b2))
  - Long names were refused here, and a folder kept only on this computer was synced if its name differed in the case of an umlaut
- If the server redirects to another address, "Connect" names that address instead of reporting a wrong password ([7fe2e3a](https://github.com/inventory69/simple-notes-desktop/commit/7fe2e3a27f8242af330f95ee34fa3cc6e410ce24))
- The app connects by itself once the server is reachable again after a start without it ([53ad216](https://github.com/inventory69/simple-notes-desktop/commit/53ad2165047d289b5550c92fb2dfdf710a66bade))
- A slow connection attempt no longer brings back an account or password you have changed in the meantime ([0b5472c](https://github.com/inventory69/simple-notes-desktop/commit/0b5472c275c8ce8b461074b2b0dbbb148b2a35dd))
- A sync that could not read the list of notes from the server is shown as failed instead of successful ([726b593](https://github.com/inventory69/simple-notes-desktop/commit/726b5935995aaf8d57afe134bc72e8eeb35fa9ad))
- Search from the start view finds notes in all folders ([9210fd0](https://github.com/inventory69/simple-notes-desktop/commit/9210fd0fa602cb79fa1546e4ba335a1a63fdf91a))
  - Reported in [#16](https://github.com/inventory69/simple-notes-desktop/issues/16)
- Links in the preview of a note open in the browser instead of replacing the app ([959a9d9](https://github.com/inventory69/simple-notes-desktop/commit/959a9d9a1447585397d01edf5d03181c627534fa))
- AppImage: links and "Add to calendar" open the browser and the calendar on newer systems too ([f498e3a](https://github.com/inventory69/simple-notes-desktop/commit/f498e3af4f07d4ec65c769f6e77671f719462c60))
  - On Ubuntu 26.04, for example, nothing happened, because the opened program loaded the older libraries of the AppImage
- Linux: browsers opened from the app, such as GNOME Web, keep their sandbox ([749c673](https://github.com/inventory69/simple-notes-desktop/commit/749c673ec6579cbc0599e65673a1c62a1eceb409))
- Closing the app right after typing no longer loses the last words ([9d3107d](https://github.com/inventory69/simple-notes-desktop/commit/9d3107de81e64182e574b1925741ce4c74fb2084))
  - The open note is saved before the app ends, also from the tray menu and before an update; if that fails, the app asks first
  - Logging out or shutting down no longer drops them either: the note is saved when the window is hidden in the tray and, with autosave, as soon as the window loses the focus ([fac6816](https://github.com/inventory69/simple-notes-desktop/commit/fac681602bceaba9b568cceb3ee68a43670c1f4e))
  - F5, Ctrl+R and "Reload" in the right-click menu no longer restart the app and drop unsaved text; that menu now only appears on text and links
- Clicking the card of the open note no longer drops text that was not saved yet ([fbdded0](https://github.com/inventory69/simple-notes-desktop/commit/fbdded06f8933b27582664ebf184ada5c046c7d1))
- Ctrl+B, Ctrl+I and Ctrl+Z only change the open note while you are in it, no longer from the search field or the settings ([e64ef5b](https://github.com/inventory69/simple-notes-desktop/commit/e64ef5bb82a2f81750351db49d69334375f0c1cc))
  - Ctrl+I without a selection no longer puts the whole paragraph in italics, and Ctrl+F no longer opens a second search bar in the note
- Placeholders and selected text are readable in all themes ([e37f62a](https://github.com/inventory69/simple-notes-desktop/commit/e37f62aeee7bfa327e75491f2ba7a8ae78348dea))
- Printed checklists no longer strike through open sub-items of a done item ([e37f62a](https://github.com/inventory69/simple-notes-desktop/commit/e37f62aeee7bfa327e75491f2ba7a8ae78348dea))
- Turning on encryption in the Android app no longer fails with "Some files on the server can't be read" after this app created the shared deletion list ([c0045f2](https://github.com/inventory69/simple-notes-desktop/commit/c0045f2de0c7e2c50e7c071542bbd81971c9eee1))
- The "What's new" card and the update notice are part of the note list now and no longer cover a note or an open dialog ([d778def](https://github.com/inventory69/simple-notes-desktop/commit/d778defa9bed318878bb20c75e18ee7bcea403f2), [9210fd0](https://github.com/inventory69/simple-notes-desktop/commit/9210fd0fa602cb79fa1546e4ba335a1a63fdf91a))
- Images with 16 bits per channel or in grayscale can now be inserted with compressed or lossless image quality ([ae0cbdc](https://github.com/inventory69/simple-notes-desktop/commit/ae0cbdcd211e863e1398c03226665576632d3c16))
- A folder named `.` or `..` in the shared folder list can no longer make the app delete all notes or the whole WebDAV directory on the server ([339ceb1](https://github.com/inventory69/simple-notes-desktop/commit/339ceb13ee2bd8b70643f18a23440ec78561393e))
- A full disk or a crash while saving no longer leaves an empty notes file, which looked like "no notes" on the next start ([325357f](https://github.com/inventory69/simple-notes-desktop/commit/325357fa9113e2c5b194810ff8d587a7efa24da6))
  - A file that cannot be read is kept as `.broken`, and saving a note to a full disk shows an error and is tried again
- Cancelling a change of server or sync folder no longer stores the new target ([da02ce1](https://github.com/inventory69/simple-notes-desktop/commit/da02ce10d5766cbb504b1cd06d79b0f206a6c12b))
  - Nothing is changed until the server has been reached; if the switch fails, the old settings are put back
- The warning before switching to another server or sync folder also counts notes with an open conflict ([f28f663](https://github.com/inventory69/simple-notes-desktop/commit/f28f66314f697a7440a6dfba0ba3e5661bb1a015))
- Turning on Markdown export or taking notes along to a new server no longer overwrites the other version of a note with an open conflict ([d3879de](https://github.com/inventory69/simple-notes-desktop/commit/d3879de14fbe7ca7648cd3988c5cd4114c767f50))
  - After a change of server, a folder that could not be listed is no longer marked as local-only for good
- Editing a note again soon after its upload no longer ends in a conflict on Nextcloud ([a958d0b](https://github.com/inventory69/simple-notes-desktop/commit/a958d0b6ce9d99929d9ea55a3caf2566a3963fdd))
  - Syncing with Apache no longer fails because the server had just closed the idle connection
  - A note that was moved and then permanently deleted no longer comes back, and a note permanently deleted on another device also leaves the trash here
  - Images that only the server version of a note uses are no longer deleted from the server
- Renaming a folder now reaches the other devices, and the old name no longer comes back as an empty folder ([66c4780](https://github.com/inventory69/simple-notes-desktop/commit/66c478089541bed7142061c7a1fbb40373b57b77))
  - Renaming a folder to an existing name is refused; upper and lower case count as the same name
- Text typed while a save is running is no longer lost, and notes without changes are no longer saved and uploaded again ([8a97903](https://github.com/inventory69/simple-notes-desktop/commit/8a979035823011797ac625ed747c9bb5c82099d1))
  - Unsaved text is kept when switching notes or saving the settings, also with autosave off or after a failed save
  - Saving the open note no longer undoes a move, pin, archive, trash or color that was set from the note list
- Folder deletions and colors from other devices now arrive, and deleting a folder no longer removes notes that another device added or changed ([bd23ecb](https://github.com/inventory69/simple-notes-desktop/commit/bd23ecb07205bd54e6fd7c3e8340ba0208b7b5f0))
  - A failed read no longer overwrites the shared folder and deletion lists with an empty state
  - "Use server" now works for notes that were moved on the server
- Notes in the trash keep their server file when their folder is deleted ([b53b43e](https://github.com/inventory69/simple-notes-desktop/commit/b53b43e28528f2df5b03d224244a8f380b29b3fb))
- Search results no longer vanish when a note is saved or a sync finishes, and a short click no longer starts multi-select ([a53fb69](https://github.com/inventory69/simple-notes-desktop/commit/a53fb69b042c3c553667806e69e17aa87ad13583))
- Checklists keep the focus, the caret and the scroll position when ticking, deleting or syncing ([9b26555](https://github.com/inventory69/simple-notes-desktop/commit/9b2655599d01ade925d4cb3f96f94f2cb38fc23b))
  - Long items are no longer cut off after the window width changes
- Tab indents a checklist item by the order shown on screen, also while checked items are sorted below ([7974aff](https://github.com/inventory69/simple-notes-desktop/commit/7974affb40c36094c7b8427cb02b46b9e278e2fa))

### Documentation

- New README with current pictures, a list of all features and shortcuts, and a troubleshooting page ([01eba74](https://github.com/inventory69/simple-notes-desktop/commit/01eba74a91decc5b3baa525216c44a845e4975b0))
  - The setup guide no longer describes an outdated server configuration, and the Arch Linux guide starts with the AUR package

## [0.17.0] - 2026-12-16

### Added

- Checklists show and edit sub-items, matching the Android app since v2.24.0 ([a357034](https://github.com/inventory69/simple-notes-desktop/commit/a357034f6e2346094f12814c4792d20c2b512aa0))
  - Tab indents an item and Shift+Tab outdents it; a new item created with Enter keeps the level of its neighbors
  - Checking an item checks its sub-items, and unchecking a sub-item of a checked item unchecks that item as well
  - A checked sub-item stays with its open parent; only whole groups move below the separator, and every sort mode keeps groups together
  - Dragging an item moves its sub-items along, and dropping it inside a group turns it into a sub-item
  - The note list, sharing, printing and the calendar export show the indent too
  - Notes without sub-items read and save exactly as before

### Changed

- Checklists sorted by creation date in the Android app now keep that order on the desktop instead of falling back to the manual order ([a357034](https://github.com/inventory69/simple-notes-desktop/commit/a357034f6e2346094f12814c4792d20c2b512aa0))

## [0.16.1] - 2026-11-27

### Fixed

- Pressing Enter while the conflict dialog pops up during typing now keeps your text; the dialog used to default to the server version and discarded it ([ff2aff6](https://github.com/inventory69/simple-notes-desktop/commit/ff2aff687a4e6bfcf1575722d4ee729c144f1836))
  - The dialog offers Keep mine, Use server and Cancel; after Cancel it no longer returns on every sync, and the ⚡ badge in the note list resolves the conflict later
  - Reported by [@TobyMaroni](https://github.com/TobyMaroni) with a screenshot from [@Willem243](https://github.com/Willem243), closes [#12](https://github.com/inventory69/simple-notes-desktop/issues/12)
- Servers that reject every upload carrying a version check, such as Nutstore, no longer turn each edit into a conflict ([5183c21](https://github.com/inventory69/simple-notes-desktop/commit/5183c21ed0b22289e6cefe0ffa1c086edf907882))
  - After such a rejection the app checks whether the file on the server is unchanged and then uploads normally; a real change from another device is still a conflict
- Moving a note to another folder no longer marks it as a conflict on Nextcloud and Apache ([a98de96](https://github.com/inventory69/simple-notes-desktop/commit/a98de96623f85512092875342edc4f6122afcdf9))
  - Moving a note to another folder and back before it synced no longer deletes it from the server
- Saving a note that sync updated from another device while it was open now marks a conflict instead of overwriting the other version, for example with autosave off ([ce33ea3](https://github.com/inventory69/simple-notes-desktop/commit/ce33ea3175571ca27b7e9bca3dc947bbc5cf4ed1))
- The activity log shows the reason next to each conflict and wraps long entries instead of cutting them off ([43d8ef6](https://github.com/inventory69/simple-notes-desktop/commit/43d8ef68ce991e7a7f7b5c70be887af668cfe57e))

## [0.16.0] - 2026-10-25

### Added

- Print notes and checklists from the note menu or with Ctrl+P, which used to print the whole app window ([1b23ab5](https://github.com/inventory69/simple-notes-desktop/commit/1b23ab580da2b8651f5c425796fddad2c307057e))
  - Only the open note is printed, black on white regardless of theme; checked items are struck through and images print at their position
  - On Windows the date, title and URL header and footer that WebView2 adds are removed

### Changed

- The note list now shows and sorts by the last content edit, so pinning, coloring or moving a note no longer makes it look freshly edited ([e68a15a](https://github.com/inventory69/simple-notes-desktop/commit/e68a15a8db5cbcec91f12961f526cf06f676abe9))
  - Reads and writes `contentUpdatedAt`, the field Android v2.21.0 introduced; notes without it fall back to `updatedAt`
  - The content time only moves when the title, text or checklist actually changes

## [0.15.2] - 2026-10-04

### Fixed

- Notes inside folders now show up with Koofr and other WebDAV servers that list folders without a trailing slash; the folder appeared but stayed empty ([76c0564](https://github.com/inventory69/simple-notes-desktop/commit/76c0564e757cb57350d2d71aaf6ec94c1ab90bb2))
  - A folder is now recognized by its WebDAV collection marker, the same rule as in the Android app
  - On these servers the image folder itself no longer counts as an image
  - Reported by [@HudHudh](https://github.com/HudHudh), closes [#10](https://github.com/inventory69/simple-notes-desktop/issues/10)
- Sync now works with WsgiDAV, Apache (mod_dav) and other servers that answer with a different XML namespace prefix ([93d92a0](https://github.com/inventory69/simple-notes-desktop/commit/93d92a0dcb6eb8c392a94de8a175efd560990f4f))
  - WsgiDAV: notes inside folders were missing, the same symptom as #10
  - Apache: images added on another device never reached the desktop, and the server listing gave no basis for conflict detection
- Edits from another device are no longer overwritten on servers that send no ETag after an upload, such as Apache: the desktop now fetches it right after the upload, like the Android app ([bce0636](https://github.com/inventory69/simple-notes-desktop/commit/bce0636cba699873a3b74ea70ba1e3f7f111a94a))

## [0.15.1] - 2026-10-04

### Fixed

- The window now fits small screens: on first start, or with a size saved on a larger monitor, it could reach past the screen edge with the title bar out of reach, for example on a 1366x768 laptop. It is now reduced to fit and centered before it first appears ([8792247](https://github.com/inventory69/simple-notes-desktop/commit/8792247da5af6ba56a8b61bc10a84bae50a4974d))
  - Maximized windows and windows that already fit are left as they are

## [0.15.0] - 2026-10-03

### Added

- Table button in the Markdown toolbar (Android parity): inserts a table skeleton with the first header selected, and adds a row at the end when the cursor is already inside a table ([42f10c2](https://github.com/inventory69/simple-notes-desktop/commit/42f10c2d85c78b2dcbb727d33e9ddeaf9f8d45f6))
- Preparation for the upcoming end-to-end encryption: when another device encrypts the sync folder, sync pauses instead of overwriting anything on the server ([5505b28](https://github.com/inventory69/simple-notes-desktop/commit/5505b281441cdac8afc50d6f8108b60d8b848786))
  - Every sync first checks for the folder's encryption marker; nothing is uploaded, downloaded or deleted while it is present, and your notes keep working locally
  - A banner explains the pause, also right after a restart without server access, and the connection test says when a folder is encrypted ([4e77a55](https://github.com/inventory69/simple-notes-desktop/commit/4e77a5528e530c91dc82c41c18174055e6d7a246))
  - Sync resumes on its own once encryption is turned off on the other device

### Changed

- Tables render like on Android in the preview and in shared HTML: typing into the delimiter row no longer turns the table into raw pipes, an extra cell widens the table instead of being cut off, and column alignment (`:---:`, `---:`) is applied ([e730663](https://github.com/inventory69/simple-notes-desktop/commit/e730663027e4e08b5e7f36bb8c5cb74ae3458762))
  - The note list shows table rows as plain text ("Name · Value") instead of raw pipes
- License changed from MIT to the GNU Affero General Public License v3.0, the same license as the Android app ([a979a64](https://github.com/inventory69/simple-notes-desktop/commit/a979a64a02dc1dd47b062b5cf6f48af81ceb1ff2))

## [0.14.0] - 2026-09-07

### Fixed

- Two devices editing the same note no longer silently overwrite each other: before uploading, sync checks whether the server copy has moved since the local edit and flags a conflict instead of writing over it ([0da7167](https://github.com/inventory69/simple-notes-desktop/commit/0da71673d395bb60007fa92b61d3949e5d8e7d91))
  - Uncertain cases still upload as before, so a sync can never get permanently stuck
- Devices no longer drift apart when the server copy changes without a newer timestamp — for example after another device resolved a conflict with "keep mine", whose result arrives with an older timestamp than the local copy ([774ce4e](https://github.com/inventory69/simple-notes-desktop/commit/774ce4e6f0e1e0e4da98b5d81ae5a1326e3d1953))
  - Unsaved local edits are kept: only notes already in sync are updated this way
- Conflict resolution now leaves sync in a consistent state; "Load server version" previously left a stale baseline behind, causing a phantom conflict on the next local edit that could discard that edit ([3c92741](https://github.com/inventory69/simple-notes-desktop/commit/3c92741ab4d03e1df70ffd8a533d788ac51394fa))

## [0.13.0] - 2026-08-04

### Added

- Default image size setting (Android parity): choose Small/Medium/Large/Full in Settings → Editor, applied automatically to newly inserted images instead of resizing each one by hand afterward ([470387f](https://github.com/inventory69/simple-notes-desktop/commit/470387f0415fa8233eb1636bfab013e6377c9e22))
- Note share via system clipboard: the editor header's calendar/archive buttons are now a single ⋮ menu with Copy with images (renders the note to HTML with images inlined), Copy as text, Add to calendar, and Archive ([0e71644](https://github.com/inventory69/simple-notes-desktop/commit/0e71644399b37ce9a61c0ce84c28d2b59fa1e322))
  - Copy image to clipboard from the image popup menu ([513d973](https://github.com/inventory69/simple-notes-desktop/commit/513d97322b8354f713ee2e0477138e13808d5823))
- Local-only activity log (Android parity): records trash/restore/purge, folder deletion, downloads, uploads, conflicts and sync failures on this device only — never synced to the server ([0277c49](https://github.com/inventory69/simple-notes-desktop/commit/0277c49f49ad79a9ca1cb45aef64d15c441bd3d7))
  - Shown as a new section in the Settings dialog, newest first, with a clear button ([3adb276](https://github.com/inventory69/simple-notes-desktop/commit/3adb276cf783d2eb62b6b48385b5f9c730344b10))
  - Requested by [@daalja](https://github.com/daalja) — closes [inventory69/simple-notes-sync#128](https://github.com/inventory69/simple-notes-sync/issues/128)

### Fixed

- A single failed folder listing or note fetch no longer trashes notes still present on the server; deletion detection now aborts on any incomplete server listing and self-heals notes previously mis-trashed this way ([998a5e8](https://github.com/inventory69/simple-notes-desktop/commit/998a5e81b5ddd833f92e48fd1879bd8318e19fdf))
  - Closes [inventory69/simple-notes-sync#128](https://github.com/inventory69/simple-notes-sync/issues/128)
- Requests to the WebDAV server now send a `User-Agent` header, fixing servers behind WAF rules that reject empty-UA requests and previously surfaced as a misleading "Invalid credentials" error ([9d80244](https://github.com/inventory69/simple-notes-desktop/commit/9d80244fb6bccfe5c6bccf69b2e036ad2772cbc4))
  - Reported by Nakamouradu972 — closes [#7](https://github.com/inventory69/simple-notes-desktop/issues/7)

## [0.12.0] - 2026-07-14

### Added

- Insert, view, and manage image attachments in notes: a toolbar button/file picker inserts images (with a configurable compression mode), previews render inline via a new `snasset:` protocol, left-click opens a fullscreen viewer, and right-click gives alignment/size/alt-text controls plus EXIF info for original-mode images ([71e7017](https://github.com/inventory69/simple-notes-desktop/commit/71e7017ea6f90787e92c0837f0479bf99a31a3e3))
  - Backed by content-addressed WebDAV asset storage: images are compressed, hashed, and synced through a dedicated `{sync_folder}-assets/` directory, with automatic upload-before-note-sync, download of missing assets, and garbage collection of unreferenced ones ([b588475](https://github.com/inventory69/simple-notes-desktop/commit/b58847573a0ced5490de7b17e563b86d6c973eeb))

### Fixed

- Foreign WebDAV clients (e.g. sync tools) creating dot-prefixed directories like `.stfolder` no longer get picked up and shown as note folders ([79dd7d8](https://github.com/inventory69/simple-notes-desktop/commit/79dd7d8598eb80ae077261fefcae5f76b00ec627))
- New notes and checklists are now properly highlighted in the sidebar when created, instead of loading into the editor without a selected row ([f323e34](https://github.com/inventory69/simple-notes-desktop/commit/f323e3482a22c85bb619c836a4a6218111b51d98))

## [0.11.0] - 2026-07-06

### Added

- Note archiving (Android parity): notes can be archived instead of deleted, hiding them from the main list and folder counts while staying fully synced; adds archive/unarchive from the editor and bulk selection, plus a dedicated Archive view mirroring Trash ([1a3dd6b](https://github.com/inventory69/simple-notes-desktop/commit/1a3dd6b73ddcc76cd3f9f576a89fb5cda7f6b624))
- "Add to calendar" for notes and checklist items: generates a standard .ics event and opens it with the OS default handler, mirroring the Android app's calendar hand-off ([f98ac17](https://github.com/inventory69/simple-notes-desktop/commit/f98ac17c8770c872d7016b853d43f2ae8f7823dd))
- Markdown export is now optional, off by default, with its own Settings screen showing an "Auto-Sync: On/Off" status ([904796a](https://github.com/inventory69/simple-notes-desktop/commit/904796ace6c14ba3b3a6917b5af180195df8e179))
  - Toggling it on backfills the `.md` mirror for existing notes ([232e01b](https://github.com/inventory69/simple-notes-desktop/commit/232e01b5499a4516f00d8c21f47da3c43a1aabc7))
- Changing the WebDAV server URL or sync folder now prompts to migrate (upload local notes and merge) or replace (discard local data and pull the new target), matching the Android app instead of reconnecting silently ([597ec60](https://github.com/inventory69/simple-notes-desktop/commit/597ec60e8b288528fb97b09f0934a74378cc804d))

### Fixed

- Preview toggle now fully swaps the editor for the preview pane instead of splitting them top/bottom ([a48994e](https://github.com/inventory69/simple-notes-desktop/commit/a48994ed1f0b6d5399b9fa4c545834df970d377b))
- Sidebar preview and meta text now stay readable against colored note backgrounds in both light and dark mode ([5418467](https://github.com/inventory69/simple-notes-desktop/commit/5418467f8ad058ef6a4fae14eb6fec63ed394aac))

### Documentation

- Refreshed README with local-first architecture, folders, themes, and shortcuts, plus updated screenshots (EN+DE) ([dba0a92](https://github.com/inventory69/simple-notes-desktop/commit/dba0a925eefe514d96c9c3078e732976229d1f53), [a0ea27c](https://github.com/inventory69/simple-notes-desktop/commit/a0ea27c9082c5c93d57e49e5bc6bfcf9a7b245de))

## [0.10.0] - 2026-07-01

### Added

- Post-update "what's new" changelog dialog: a teaser popup after an app update (or on first launch) highlights recent changes, with a link to a full changelog view rendering `CHANGELOG.md` as per-version cards ([1d5aa72](https://github.com/inventory69/simple-notes-desktop/commit/1d5aa7287ac48f65cd20b964b4574e26dc1c68c7))
  - Also reachable anytime via Settings → About → View changelog
- Collapse toggle on note list section headers (Pinned, Folders, Notes), useful for long pinned or folder lists; collapsed state persists across restarts ([9d5f3f0](https://github.com/inventory69/simple-notes-desktop/commit/9d5f3f09e4e82fd93c0bd2a17f77ff8e459da6dc))

### Fixed

- Folder options menu ("...") now closes on a second click of its own trigger, matching the sort menu, instead of requiring a click elsewhere ([1f777b7](https://github.com/inventory69/simple-notes-desktop/commit/1f777b71755d64b9d518fccb567ad1feeef45aee))
- Startup now shows a splash loader instead of a white screen while the WebView paints and the theme loads ([f2e2db0](https://github.com/inventory69/simple-notes-desktop/commit/f2e2db093d8e0cdc4f727802b52d7a9f70cbc694))
- Note list now shows immediately at startup instead of waiting for the background WebDAV connection to finish ([556fbf1](https://github.com/inventory69/simple-notes-desktop/commit/556fbf189bbaddfb572370d666a89903954acdf3))

### Changed

- Removed the divider line above the settings save/cancel buttons ([2225810](https://github.com/inventory69/simple-notes-desktop/commit/22258104f2faa5d6293baefaad85e1bf2f4b8c86))

### Technical

- Guarded intentional `!important` CSS rules with biome-ignore comments so `pnpm lint:fix` can no longer strip them ([675686d](https://github.com/inventory69/simple-notes-desktop/commit/675686d07e71e6d3348de7dbeafd89626178b9d5))

## [0.9.1] - 2026-06-30

### Fixed

- `.hidden` elements are now reliably hidden even when overridden by higher-specificity component rules ([ba15bff](https://github.com/inventory69/simple-notes-desktop/commit/ba15bff7da547f26eaad807b233b65f938ee72ae))

## [0.9.0] - 2026-06-30

### Added

- Local-first offline architecture: all note operations write to local storage first and sync to WebDAV in the background, making the app fully functional without a server connection ([44fbb2c](https://github.com/inventory69/simple-notes-desktop/commit/44fbb2c989ccab7656561630c06329455b1df2c5))
  - A scheduler (5s debounce + 5-minute periodic) reconciles local changes with the server and emits `notes-synced` so the UI reloads without a full refresh
  - Connection dialog replaced with a Settings screen: offline toggle, server fields, non-destructive "Test connection" button
  - Sync status shown as an inline badge on the sync button instead of a modal dialog
  - Per-folder `local_only` flag; local-only folders never sync to the server
  - One-time migration moves existing `note_cache` data into the new `local_store`
  - New IPC commands: `disconnect`, `is_connected`, `test_connection`
- Settings reorganised into labelled card groups (Server, Sync, Editor, Appearance, App) with the offline-mode toggle and Test Connection button at the top ([44fbb2c](https://github.com/inventory69/simple-notes-desktop/commit/44fbb2c989ccab7656561630c06329455b1df2c5))
- 15-theme system with visual swatch picker: Breeze Light/Dark, Catppuccin Latte/Frappé/Macchiato/Mocha, Nord, Gruvbox Dark/Light, Tokyo Night, Rosé Pine, Rosé Pine Dawn, plus System/Light/Dark ([71b2de9](https://github.com/inventory69/simple-notes-desktop/commit/71b2de9b35a2b5c7686c08190a2e9a19692310a8))
  - Token-based architecture with 8 new CSS custom properties; `data-mode="light|dark"` decouples dark-mode rules from specific theme IDs
  - Theme selector replaced with a visual swatch grid (3-dot color preview per theme)

### Fixed

- Selection background now uses theme colors in all 15 themes; note-list preview links are styled with `--color-primary` and open in the system browser ([de9e6fe](https://github.com/inventory69/simple-notes-desktop/commit/de9e6fe02207ba22dfc6a284be2619112414c046))
  - CodeMirror's baseTheme specificity required a `!important` override on `.cm-selectionBackground` resolved via `color-mix`
  - Preview links previously had `pointer-events:none` and fell back to browser-default blue
- WebDAV connection now fails fast with a 5-second timeout for unreachable hosts instead of hanging for 30 seconds ([eea5150](https://github.com/inventory69/simple-notes-desktop/commit/eea5150b07b1ddece59878e5c35e721494b3166a))
- CodeMirror gutter background now correctly uses theme tokens instead of the hardcoded `#f5f5f5` from `basicSetup` ([4e49888](https://github.com/inventory69/simple-notes-desktop/commit/4e49888d80c26ef3ef0073e3ea13e7d23c52be83))

### Changed

- Live Markdown preview and note-list search are debounced (200ms and 150ms respectively) to avoid redundant rendering while typing ([10b4f21](https://github.com/inventory69/simple-notes-desktop/commit/10b4f218594b2a8d18f690c49d0e95f351570108))

## [0.8.0] - 2026-06-16

### Added

- Background sync engine with conflict detection and resolution (`feat(sync)`)
  - PENDING notes are pushed to the server on each sync run; a disk-persisted note cache tracks each note's last-synced timestamp and status between runs
  - Server notes newer than the last sync are flagged CONFLICT; server-side deletions become DELETED_ON_SERVER
  - ⚡ conflict and 🗑 deleted-on-server badges in the note list open a keep-mine / use-server resolve dialog
  - `sync` and `resolve_conflict` IPC commands; a sync lock prevents concurrent runs
- Trash with soft-delete, restore, and permanent delete, matching Android (`feat(trash)`)
  - Deleting a note now moves it to trash (`trashedAt`) instead of removing it; a dedicated trash view shows trashed notes with a countdown to permanent deletion, plus Restore, Delete permanently, and Empty Trash actions
  - Permanent deletes are recorded in a shared `deletions.json` ledger so removals propagate across devices; `list_notes` zombie-cleans notes the ledger says were deleted elsewhere
- Local-only folders with offline note storage (`feat(sync)`)
  - Notes in local-only folders are stored in an on-disk JSON sidecar instead of the WebDAV server; all CRUD routes through the local store
  - Folder context menu toggles "Make local-only / Include in sync" with a Remove / Keep / Cancel choice for existing server copies
  - An offline sync queue persists folder tombstones and pending deletions, drained on the next successful connect
- Markdown syntax highlighting and a formatting toolbar in the editor (`feat(editor)`)
  - CodeMirror highlights headings, bold, italic, strikethrough, code spans, and links, dimming syntax markers to match Android
  - 9-button toolbar (bold, italic, strikethrough, heading, code, link, bullet list, checklist item, horizontal rule) with Ctrl+B / Ctrl+I shortcuts
- Inline markdown rendering in note-list previews — bold, italic, strikethrough, inline code, and links render in sidebar preview lines for text notes (`feat(ui)`)
- Font size setting with a five-level chip selector (small/system/normal/large/xlarge), applied via a `--font-scale` custom property with live preview (`feat(ui)`)
- Default open mode for text notes — open existing text notes directly in preview when configured (`feat(settings)`)
- Color accent line on the editor header for notes with a color, matching the Android toolbar accent (`feat(editor)`)
- New text notes auto-focus the content area; new checklists create and focus an initial empty item (`feat(editor)`)
- Auto-scroll the checklist container while dragging an item to the top or bottom edge during reorder (`feat(checklist)`)

### Fixed

- Deleting a folder without keeping its notes now moves them to trash instead of hard-deleting them (`fix(sync)`)
- Folder rename and delete now clean up the old WebDAV JSON and Markdown directories instead of leaving them orphaned (`fix(sync)`)
- Excluding a folder from sync with "Remove from server" now deletes the folder directories on the server, matching Android (`fix(sync)`)
- Re-including a local-only folder now removes its stale tombstones from `deletions.json`, preventing re-uploaded notes from being treated as deleted (`fix(sync)`)
- Checklist items now move to the correct sort group immediately on checkbox toggle in MANUAL sort mode, with focus preserved (`fix(checklist)`)

## [0.7.0] - 2026-06-01

### Added

- Folder support: notes can be organised into folders, matching Android app v2.7.0 (`feat(folders)`)
  - **Requires Android app ≥ 2.7.0** — notes moved into folders are stored in subdirectories on the WebDAV server and will not be visible to older Android versions
  - Folders appear in the sidebar as cards with note-count badges; right-click for rename, delete, or color
  - Deleting a non-empty folder offers a "Keep notes (move to Root)" checkbox
  - Multi-select toolbar gains a "Move" button to batch-move selected notes into any folder or back to root
  - A one-time compatibility notice is shown before the first folder is ever created
- Resizable sidebar: drag handle between the sidebar and editor area lets you adjust sidebar width (150–520 px); chosen width is remembered across sessions (`feat(ui)`)
- Dialogs can now be dismissed by clicking on the backdrop outside the dialog box (`feat(ui)`)
- Batch color picker pre-selects the shared color when all selected notes have the same color, and toggles closed if the picker is already open (`feat(ui)`)

### Changed

- Editor title and action buttons wrap to a second row on narrow windows; responds dynamically to sidebar width changes without a fixed breakpoint (`feat(ui)`)

## [0.6.4] - 2026-05-28

### Fixed

- Windows: update check now retries up to 3 times on transient network errors (`fix(ui)`)
  - GitHub releases route through two CDN redirects to Azure Blob Storage; the Azure edge connection occasionally resets on Windows before a response arrives — retries work around this
  - "Check for Updates" button shows "Checking… (retry 2/3)" progress; startup toast retries silently in the background without blocking app launch
- Windows: `latest.json` is now served from GitHub Pages (Cloudflare CDN) as the primary updater endpoint, eliminating the Azure Blob Storage redirect chain (`fix(ci)`)
  - GitHub Releases URL kept as fallback
  - CI automatically deploys `latest.json` to Pages after each release via a new `deploy-pages` workflow job

## [0.6.3] - 2026-05-28

### Added

- Windows: startup update notification — a small toast in the bottom-right corner appears once at launch when a newer version is available, with an Install button (`feat(ui)`)
  - Toggle in Settings → Updates: "Show update notifications" (on by default)
  - Silent on network error at startup; the manual "Check for Updates" button still shows errors

### Fixed

- Windows: network errors during update check now show a readable message instead of a raw reqwest error (`fix(ui)`)
  - Signature mismatch errors (root cause of the v0.6.1→v0.6.2 update failure) now explicitly say "reinstall manually from GitHub" rather than crashing silently
  - Both updater commands now use a 30 s timeout via `updater_builder()` instead of the library default

## [0.6.2] - 2026-05-28

### Fixed

- Checklist: sidebar preview now applies the note's sort option (Unchecked First, Checked First, Alphabetical, Manual) instead of always sorting by raw order (`fix(checklist)`)
  - Applies the same sort logic as the editor, including Android-parity `originalOrder` tiebreaker for Manual mode
- Checklist: typing in an item after autosave no longer silently updates the wrong entry — server response no longer replaces the editor's live item list (`fix(checklist)`)
- Colored notes: selected-state highlight now uses a neutral darken/lighten tint (18% black / 20% white) instead of a fixed blue blend, keeping the note color visible under selection (`fix(ui)`)
- Notes list: relative timestamps ("5m ago", "2h ago") now refresh every 60 s in-place without triggering a full list re-render (no scroll-position resets) (`fix(ui)`)
- Windows: `latest.json` was missing from some releases because a stray newline in the signing-password env var caused `tauri-action` to skip the updater upload; fixed by switching from heredoc to direct assignment (`ci`)

## [0.6.1] - 2026-05-28

### Added

- Windows: in-app updater — "Check for Updates" button in Settings downloads and installs the latest release silently via NSIS passive mode; no admin rights required (`currentUser` install mode)
  - Update check and install driven by `tauri-plugin-updater`; Linux/macOS always returns "up to date" (package manager handles updates on those platforms)
  - Installer config: `installMode = currentUser` places the app in `%LOCALAPPDATA%\Programs`; settings in `%APPDATA%` survive an uninstall+reinstall cycle

### Fixed

- Linux: KDE Wayland taskbar shows generic icon instead of app icon — fixed by overriding the `xdg_toplevel` app_id to `simple-notes-desktop` via `gdk_wayland_window_set_application_id()` at window creation time
  - AUR: `.desktop` file renamed to `simple-notes-desktop.desktop` (freedesktop convention) to match the new app_id
  - `StartupWMClass` in the `.desktop` template corrected to `simple-notes-desktop` for X11 startup notification matching

## [0.6.0] - 2026-05-27

### Added

- Pinned notes — pinned notes always stay at the top of the list; sidebar shows "Pinned" / "Notes" section headers when any note is pinned; pin icon in the note meta line; batch Pin/Unpin buttons in the multi-select action bar (Android parity)
  - Backend: new `pin_notes` command sets `isPinned = Some(true)` or `None` (not `false` — Android-compatible); `NoteMetadata` carries `is_pinned` so the sidebar renders the icon without a full GET

- Note color picker — 11-color Keep-compatible palette matching Android v2.5.0; color swatch shown in the sidebar item; picker popup in the editor header; batch color change via Multi-Select
  - New `color_notes` backend command; `NoteMetadata` carries `color` for sidebar rendering
  - New `src/utils/ColorPicker.js` singleton popup; `src/utils/noteColors.js` palette with light/dark variants

- Note list sort selector — five sort modes matching Android: Last modified, Last created, Alphabetical A→Z, By note type, By color; plus Ascending/Descending direction toggle; preference persisted in `localStorage`
  - Sort button turns blue when a non-default option or direction is active; tooltip shows current sort + direction
  - `NoteMetadata` gains `created_at` field to support Last created sort without a full GET

- Checklist: Ctrl+Enter and a `+` button in the editor header as additional ways to add a new item (Android parity); bottom "+ Add Item" button delegates to the same `addChecklistItem()` method

### Fixed

- Checklist `MANUAL` sort now uses `originalOrder` for Android-parity — item order no longer drifts between apps after drag-drop or insert
  - `ChecklistItem` gains a first-class `original_order: Option<i32>` field (promoted out of the `extra` catch-all)
  - `_renumberOrders()` cements `order = originalOrder = i` after every structural change; `_fixPreF04Orders()` derives `originalOrder` on load for pre-v1.9.0 notes without the field (no save triggered)

- Window clamped to monitor bounds on first start so it never opens partially off-screen on multi-monitor or lower-resolution setups; window size persisted across restarts via `tauri-plugin-window-state`
  - Previous clamp ran in Rust before the Wayland surface was mapped (`outer_size()` returned 0×0); new JS clamp runs after DOM load with a 200 ms delay and accounts for OS titlebar height

- OS color-scheme changes now update the system theme live — no restart required when the system switches light/dark
  - `applyTheme('system')` now holds a persistent `MediaQueryList` and listens for `change` events

- Empty checklist items no longer reach the server on any save path (autosave timer, Ctrl+S, note-switch flush)
  - `_sanitizeForSave()` returns a cleaned shallow copy without mutating the note (keeps Undo snapshots intact)
  - Previous gap: `saveNoteImmediate()` had no empty-item guard; switching notes within the autosave debounce window could flush a blank item

- Per-note save queue prevents out-of-order writes — concurrent `saveNote()` calls for the same note now execute in submission order; saves for different notes still run concurrently

- Sort menu click-handler leak fixed — rapid open/close cycles no longer leave a stale `document` listener that consumes unrelated clicks

- Checklist blur timer guarded against note-switch — the 200 ms blur `setTimeout` now captures the note ID and item ID and bails if either changed before it fires; checkbox toggle skips `renderChecklist()` on MANUAL sort (preserves keyboard focus and scroll position)

- Stale save status no longer shown on the wrong note — `saveNoteImmediate()` now checks the active note ID before updating the sync-status indicator, so a late response from a previous note no longer flashes "Save error" on the newly opened note

- New checklist item always inserted as the last unchecked entry, not at array index 0 — a checked item at index 0 previously caused the new item to appear second after re-render

- Scroll position reset to top when switching notes — switching from a scrolled note no longer leaves the new note's editor/checklist/preview container scrolled to a mid-point

- Scroll buffer added when appending checklist items — new item is nudged 48 px into view so it doesn't sit flush against the viewport bottom edge

- Sync folder sanitization is now ASCII-only (matching the JS frontend regex) — Unicode letters such as é, ö were previously accepted by Rust but rejected by JS, silently producing mismatched server paths; `c.is_ascii_alphanumeric()` is now used on both sides

- Empty note title falls back to `untitled-{id[:8]}` for Markdown export; Markdown `PUT` errors propagated to the caller instead of only logged

- Failed note loads in `list_notes` logged to stderr instead of silently skipped — a single unreachable note no longer disappears from the list without any trace in app logs

- Poisoned Rust mutexes recovered gracefully — `lock_recover()` extracts the inner value instead of panicking; a panic while holding `WebDavState`/`DeviceIdState`/`TraySettings` no longer permanently breaks the affected lock

- Note list re-sorted in local cache immediately after save — color or pin changes are reflected without waiting for the next full sync

- Checklist item delete button always visible (raised resting opacity from 0 to 0.5; larger click target)

- Background save errors now shown in the sync-status line — `saveNoteImmediate()` previously only logged failures to the console

### Technical

- `save_settings` keys auto-derived from the `Settings` struct via `serde_json` serialization loop — adding a new field no longer requires a matching manual `store.set()` call; new `test_get_settings_keys_match_settings_struct` CI test catches struct/key drift
- Dead checklist/note helper methods removed from `models.rs`; PROPFIND and MKCOL as module-level `LazyLock` statics in `webdav.rs` (eliminates repeated `Method::from_bytes().unwrap()`)
- CI release body now shows only section headers and top-level bullets; sub-bullets and `**bold**` markers stripped by the awk/sed extractor

## [0.5.0] - 2026-05-23

### Fixed

- **Cross-app data loss: Android fields now preserved on desktop save**
  - Desktop round-trips (`save_note`) were silently dropping all fields unknown to the Rust model,
    including `color`, `labels`, `isPinned`, `importedAt` (Note) and `originalOrder`, `createdAt`,
    `indentationLevel` (ChecklistItem) — causing Android note colors and labels to disappear after
    any desktop edit
  - `Note` and `ChecklistItem` now carry explicit fields for the near-term Android v2.5.0 features
    plus a `#[serde(flatten)]` catch-all for future fields; no desktop-visible changes
  - Markdown export updated accordingly: `color`, `labels`, `pinned`, `imported` frontmatter lines
    written when set (matching Android `Note.toMarkdown` format)

- **Editor reloads open note after server sync**
  - "Sync Now" previously refreshed the sidebar but left the editor showing stale content;
    a subsequent save would silently overwrite the newer server version
  - If the server version is newer and the editor is clean, the note reloads silently;
    if there are unsaved changes a conflict dialog is shown ("Load Server Version" / "Keep Mine")

- **Ghost saves eliminated when switching notes after autosave** (`fix(editor)`)
  - `scheduleSave()` left a stale timer ID set, causing every note switch after an autosave to
    flush an extra save of the previous note; Android reported 2–3 notes synced when only one
    was edited
  - Save now snapshots `currentNote` before the network `await` so a note switch mid-request
    can no longer overwrite the wrong note

- **Stale markdown file deleted when note title changes** (`fix(sync)`)
  - Renaming a note now fetches the current server title before writing; if the title changed the
    old `{title}.md` is deleted first, preventing `.md` file accumulation in the `-md/` folder

- **Markdown `sort:` field written as SCREAMING_SNAKE_CASE** (`fix(sync)`)
  - Desktop was writing `sort: unchecked_first`; Android writes `UNCHECKED_FIRST` (raw enum value)

- **Preview toggle button state reset when switching notes** (`fix(ui)`)
  - `previewToggleBtn` kept its active (blue) highlight when switching away from a previewed note

- **Linux/AppImage crash on Fedora Silverblue 41+ and similar immutable distros** (`fix(linux)`)
  - WebKit sandbox conflicts with the host container runtime, causing an EGL_BAD_PARAMETER crash
    at startup; GStreamer VA-API probe before WebKit init caused a secondary crash
  - Fixed by setting `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` and `GST_VAAPI_ALL_DRIVERS=1`
    in `main.rs` (before Tauri init) and in the deb/rpm launcher script
  - Thanks to [@daalja](https://github.com/daalja) for the detailed report and workaround — closes [#1](https://github.com/inventory69/simple-notes-desktop/issues/1)

- **COLRv1 emoji crash in AppImage on Fedora Silverblue / older FreeType** (`fix(ui)`)
  - Certain notes containing emoji triggered a bounds-check abort in colrv1_configure_skpaint
    when the host's Noto Color Emoji (COLRv1 format) was rendered via an older bundled FreeType
  - Fixed by setting `font-variant-emoji: text` globally; emoji render in monochrome instead of color
  - Thanks to [@daalja](https://github.com/daalja) for identifying the affected note and reproducing the crash — closes [#5](https://github.com/inventory69/simple-notes-desktop/issues/5)

### Changed

- **`Settings` deserialization simplified** (`refactor(storage)`)
  - Added `#[serde(default)]` to `Settings`; `get_settings` now deserializes from a single JSON
    map instead of reading each key individually — adding a new setting only requires updating the
    struct and `impl Default`

### Removed

- **Dead markdown parse path removed** (`refactor(sync)`)
  - `parse_markdown`, `iso_to_timestamp`, and all associated regex helpers and unit tests deleted
    from `markdown.rs`; the desktop only ever reads JSON, markdown is write-only export

### Documentation

- Stale v0.2.0 version footer and dead `docs/ARCHITECTURE.md` link in README fixed
- Contributing guide updated for current tooling, Biome semicolons convention, and full
  Conventional Commit type list

## [0.4.0] - 2026-03-03

### Added

- **Configurable Sync Folder** (Android feature parity)
  - WebDAV sync folder is now configurable instead of hardcoded `/notes/`
  - New "Advanced" section in Settings dialog with sync folder input
  - New "Advanced" toggle in Connection dialog for setting folder before first connect
  - Input sanitization: only alphanumeric, dash and underscore allowed (max 50 chars)
  - Changing the sync folder in Settings triggers automatic reconnect with notes reload

- **3-line Sidebar Previews**
  - Text notes show up to 3 lines of content instead of a single truncated line
  - Checklist notes show first 3 items with ☐/☑ icons instead of count-only summary
  - Checklists with more than 3 items show additional "X/X completed" summary line

- **Real-time Sidebar Updates** while editing (title, content, checklist changes reflect immediately)

### Changed

- Autosave debounce increased from 1s to 3s (matches Android app behavior)

### Fixed

- GTK Client-Side Decorations removed on Linux — KWin now uses native Server-Side Decorations
- Frozen titlebar buttons after tray hide/show on KDE/Wayland (use `gtk_window.present()`)
- Backspace in empty checklist item no longer deletes the item (only blur + ✕ button do)
- Checklist separator position when all items are checked or only one item exists
- Trailing "0 completed" separator on fully unchecked checklists removed
- Checklist item order gaps after deletions (sequential renormalization)
- Manual sort mode now groups unchecked above checked while preserving drag order
- Editor now clears when switching sync folders (no stale note from previous folder)
- First note no longer appears visually selected after connecting without opening it

## [0.3.1] - 2026-02-20

### Added

- Checklist items now support multiline text with word wrap and vertical scrolling
- Scroll-based gradient indicators on checklist items (matching Android parity)

### Changed

- Checklist `<input type="text">` replaced with `<textarea>` for multiline support
- Debug `println!` replaced with conditional `eprintln!` (debug builds only, stderr)
- `fix_note_type()` uses idiomatic `if let` instead of `is_some()` + `unwrap()`
- UUID regex in WebDAV client compiled once via `LazyLock` instead of per-call
- `std::env::set_var` wrapped in `unsafe` block with safety documentation
- AppImage filename in `build.mjs` reads version dynamically from `package.json`
- Workflow release notes generated automatically from CHANGELOG.md

### Fixed

- Save race condition when quickly switching between notes (pending save now flushes)
- Removed unused `syncIcon` variable in `main.js`
- Select-multiple button now uses a distinct list-with-checkboxes icon (no longer identical to the New Checklist button)
- Select-multiple button highlights blue while selection mode is active
- Batch delete button is now a clearly visible red "Delete" button (was: invisible icon-only)
- Added toolbar separator between create-actions and multi-select button

### Technical

- Added `scripts/bump-version.sh` for single-command version updates across 5 files
- Added `scripts/update-aur-sha.sh` for post-release AUR sha256sum updates
- Added `pnpm bump` and `pnpm update-aur-sha` convenience scripts
- Linting: Biome (JS/CSS) + Clippy/rustfmt (Rust) with CI enforcement

## [0.3.0] - 2026-02-18

### Added

- **Checklist Drag & Drop** reordering
  - Drag items above/below a separator to mark as done/undone
  - Visual feedback while dragging across separator

- **Checklist Separator** between open and completed items
  - Divides checklist into "open" and "done" sections
  - Draggable separator correctly shifts items during drag

- **Sort Modes** for checklists (5 modes)
  - Manual order (default)
  - Alphabetical A→Z / Z→A
  - Creation date (newest/oldest first)

- **Undo** (Ctrl+Z + toolbar button)
  - Full undo history for checklist operations (move, sort, check/uncheck, add, delete)
  - Native CodeMirror undo for text/markdown notes
  - Pointer-based undo stack, max 50 entries

- **Multi-Select** for notes in the sidebar
  - Ctrl+Click and Shift+Click to select multiple notes
  - Long-press (touch/mobile) to activate selection mode
  - Batch delete with confirmation dialog
  - Compact selection-count indicator in sidebar

- **Single-Instance Enforcement**
  - Second launch focuses the existing window instead of opening a duplicate
  - Uses `tauri-plugin-single-instance`

### Changed

- Settings dialog is now fully scrollable with action buttons always visible (no overflow)
- Multi-select bar redesigned: compact count badge instead of full-width blue bar
- Checklist item checkboxes use crisp SVG icons instead of emoji
- Sidebar correctly shows checklist icon and progress bar after WebDAV sync

### Fixed

- Drag-and-drop separator no longer collides with items during drag
- Items now visually toggle state while dragging across the separator
- Settings dialog buttons no longer covered by scrollable content on small windows

### Technical

- Added `UndoStack.js` utility (deep-clone snapshots, pointer-based, max 50 entries)
- `APPIMAGE_EXTRACT_AND_RUN=1` env var in CI for linuxdeploy without FUSE
- `NO_STRIP=true` in CI to skip strip step (linuxdeploy + `.relr.dyn` incompatibility on Ubuntu 22.04)
- Desktop template hardcoded to fix linuxdeploy icon resolution (`{icon}` placeholder was not substituted by AppImage bundler)

## [0.2.0] - 2026-02-05

### Added

- **System Tray** support
  - Minimize to tray on window close (optional)
  - Tray icon with context menu (Show Window / Quit)
  - Left-click tray icon to restore window

- **Autostart** on system boot (optional)
  - Uses native platform autostart mechanism
  - Toggle in Settings dialog

- **New App Icon** — custom-designed icon replacing the default Tauri icon
  - All platform sizes generated (32x32 through 512x512)
  - Windows ICO, macOS ICNS
  - Proper Wayland/KDE Plasma taskbar icon via desktop entry

- **Custom Dialog System** (`DialogService`)
  - Styled confirm, alert, prompt, and error dialogs
  - Replaces native browser dialogs for consistent look

### Changed

- Default window height increased from 700 to 850px
- Improved button styling in dialogs for modern look
- Settings dialog now includes tray and autostart toggles

### Fixed

- AppImage build on NTFS filesystems (local dev on Arch Linux)
- Window icon not showing on Wayland/KDE Plasma taskbar
- Strip configuration causing build failures

### Technical

- Added `tray-icon` and `image-png` features to Tauri
- Added `tauri-plugin-autostart` dependency
- Programmatic window icon setting for Wayland compatibility
- Desktop entry file for proper icon resolution on Wayland compositors
- Build script fallback for non-ext4 filesystems

## [0.1.0] - 2026-02-05

### Added

- **Markdown Editor** with CodeMirror 6
  - Syntax highlighting
  - Line numbers
  - Line wrapping
  - Keyboard shortcuts

- **Live Preview** toggle for rendered Markdown

- **Checklist Support**
  - Create/edit checklists
  - Tap-to-check items
  - Add/remove items

- **WebDAV Synchronization**
  - Connect to any WebDAV server
  - Nextcloud compatible
  - Local server support (localhost, private IPs)
  - Secure credential storage

- **Theme Support**
  - Light mode
  - Dark mode
  - System preference detection
  - KDE Breeze theme integration

- **Auto-save** with debouncing

- **Note Search** by title and content

- **Cross-platform builds**
  - Windows: MSI, EXE
  - macOS: DMG (Intel + Apple Silicon)
  - Linux: DEB, RPM, AppImage

- **About Dialog** with version info and GitHub link

### Technical

- Built with Tauri 2.0 and Rust backend
- WebKit environment variable fixes for Linux/Wayland
- Automatic AppImage creation fallback

---

[Unreleased]: https://github.com/inventory69/simple-notes-desktop/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/inventory69/simple-notes-desktop/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/inventory69/simple-notes-desktop/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/inventory69/simple-notes-desktop/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/inventory69/simple-notes-desktop/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/inventory69/simple-notes-desktop/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/inventory69/simple-notes-desktop/releases/tag/v0.1.0
