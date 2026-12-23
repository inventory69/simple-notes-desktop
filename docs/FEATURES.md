# Features

Everything Simple Notes Desktop does. What changed in which version is in the [changelog](../CHANGELOG.md).

## Writing

- Text notes and checklists. A new note opens right away and is stored once something is in it.
- Markdown with live highlighting while you type, and a rendered preview with selectable text. Choose whether notes open in the editor or in the preview.
- Buttons for bold, italic, strikethrough, headings, code, links, pictures, lists, checkboxes and tables.
- Pictures (JPG, PNG, WebP, GIF): set size, position and description with a right click in the preview, click to enlarge. Compression is configurable (compressed, lossless, original).
- Autosave three seconds after the last change. Can be turned off.
- Undo in text notes and checklists.
- Copy a note as text or with its pictures, print it, or add it or a single checklist item to your calendar.
- Words, open items and the last edit are shown under the title.

## Checklists

- Drag an item by its handle to sort. Dragging it across the divider checks or unchecks it.
- Sort manually, open first (also A to Z), done first, or alphabetically. Checked items sit below a divider with a count.
- One level of sub-items. A parent and its sub-items sort and move together, checking a parent checks its sub-items.

## Organizing

- Folders with colors. A folder can be kept on this computer, then its notes are never uploaded.
- Pinned notes stay on top in their own section. Sections can be collapsed.
- Colors for notes, the same ones as in the Android app.
- Sort by last edit, creation date, title, type or color.
- Search in titles and texts. From the start view it covers all folders, inside a folder only that one.
- Select several notes to pin, color, move, archive or delete them together.
- Archive notes you want out of the way without deleting them.
- Trash. Deleted notes stay there for 30 days and can be restored.

## Sync

- Works with WebDAV servers that accept a username and password (Basic authentication): Nextcloud, ownCloud, Nutstore, a NAS or the [Docker server](https://github.com/inventory69/simple-notes-sync/blob/main/server/README.md) from the Android repository.
- Syncs on start, a few seconds after a change and every five minutes. Your notes are always stored on this computer first, so nothing waits for the server.
- Folders become subfolders on the server, pictures are synced too.
- A note changed on two devices is not overwritten. You choose which version stays, with a side by side comparison.
- A note moved to the trash on one device is in the trash on the others. If a note is gone from the server but still here, you choose whether to keep it.
- Optional end-to-end encryption, a beta. Turn it on or off here or in the Android app, other devices join with the passphrase or the recovery code.
- Optional Markdown copies of every note on the server, for reading in other programs. This app only writes them, changes made there come back through the Android app. Not available with encryption.
- Offline mode, if you do not want any sync.

What the files on the server look like is described in [SYNC.md](https://github.com/inventory69/simple-notes-sync/blob/main/docs/SYNC.md) of the Android app.

## Desktop

- 14 themes: Light, Dark, Breeze, Catppuccin, Nord, Gruvbox, Tokyo Night and Rosé Pine, several of them light and dark. Or follow the system.
- Four text sizes.
- System tray and start with the system.
- Narrow windows show either the list or the note.
- An activity log of what happened to which note. It stays on this computer.
- On Windows the app tells you about a new version and installs it. On Linux it comes through the AUR or as a new file, see [updates](SETUP.md#updates).

## Keyboard shortcuts

| Keys | Action |
|---|---|
| `Ctrl+N` | New note |
| `Ctrl+Shift+N` | New checklist |
| `Ctrl+F` | Search |
| `Ctrl+S` | Save now |
| `Ctrl+P` | Print the open note |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` | Redo, in text notes |
| `Ctrl+B`, `Ctrl+I` | Bold, italic |
| `Enter`, `Ctrl+Enter` | New checklist item below, or at the end |
| `Tab`, `Shift+Tab` | Turn a checklist item into a sub-item and back |
| `↑`, `↓`, `Enter` | Move through the note list and open a note |
| `Ctrl+click`, `Shift+click` | Select notes, select a range |
| Menu key, `Shift+F10` | Menu of a folder or picture |
| `Esc` | One step back: menu, selection, search, folder |

## Privacy

- No account, no analytics, no ads. AGPL v3.
- The app only connects to your WebDAV server. On Windows it also asks GitHub for new versions, which can be turned off.
- The server password is stored unencrypted in the data folder of the app, on Linux in a file that only your user account can read.

## Requirements

Windows 10 or newer, or a Linux distribution from 2022 on (Ubuntu 22.04, Debian 12 or newer), both 64-bit. There is no macOS version. A WebDAV server only if you want to sync.
