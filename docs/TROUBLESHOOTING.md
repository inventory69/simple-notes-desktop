# Troubleshooting

Find your symptom, then go through the checks in order.

The **cloud** at the bottom of the note list is a good first stop: click it to see when the last sync succeeded and what went wrong. **Settings → Activity log** lists what happened to which note.

## Connecting fails

1. **"The server could not be reached."** Open the address in a browser on the same computer. If it does not load there, the problem is the network: wrong IP address, a firewall on the server, or a VPN that does not route to your home network.
2. **"The username or password is wrong."** For the [Docker server](https://github.com/notedav/notedav-android/blob/main/server/README.md), compare the username with `users:` in `config.yml`. The password there is a hash, enter the password itself in the app.
3. **Is the address right?** It needs `http://` or `https://`, the port, and for Nextcloud and ownCloud the full WebDAV path, see [the examples](SETUP.md#server). Leave out `notes/`, the app adds it.
4. **Does the server accept Basic authentication?** Digest authentication is not supported.

## Notes from the phone do not show up

1. **Same address and same sync folder?** Compare Settings → Connection with the server settings of the Android app.
2. **Click the cloud, then Sync now.** If it says that offline mode is on, connect the server first.
3. **Is the note in a folder or in the archive?** Search covers all folders, but not the archive and the trash.
4. **Is the folder kept on this computer?** A crossed out cloud on the folder means that it is not synced. Right-click it and choose **Sync this folder**.

## "Sync paused"

The sync folder is end-to-end encrypted and this computer has not joined yet. Your notes stay here and nothing on the server is changed. Click **Unlock** in the notice and enter the passphrase or the recovery code.

If the notice says that `e2ee.json` is missing, check your other devices first: was encryption turned off there, or was turning it off interrupted here? Only then choose **Sync without encryption**.

If the app says that **the other device hasn't finished encrypting yet**, open the app there and let it finish. If that device is lost, and only while this message appears, delete the folders `notes-e2ee` and `notes-e2ee-assets` on the server (with your own folder name). The readable notes in `notes` are still complete. In any other case, deleting them can destroy notes.

## Turning encryption on or off stops

The reason is shown under **Settings → Connection**. No notes are lost, on this computer or on the server.

1. **"Encryption has stopped":** Fix the reason and choose **Continue**, or **Cancel** to go back.
2. **"Encryption is still on":** Turning it off did not finish, notes are still synced encrypted. Fix the reason and choose **Try again**.
3. **"The server redirects to …":** Enter that address under Connection, often it is the one with `https://`. While encryption is being turned on, cancel first.
4. **"The server has no space left":** Both ways need as much space again as your notes and pictures.
5. **"There is already an encrypted folder on the server":** Make sure no other device is turning on encryption right now, then let the app replace it.

## "1 note to check"

The note was changed here and on another device before the two could sync, or it is gone from the server. Open it and choose in the notice above the title. Until then it is neither uploaded nor overwritten.

## The window is gone after closing it

With **Minimize to system tray** the app keeps running. Click its icon in the tray, or start the app again to get the window back. GNOME shows tray icons only with the [AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/).

## The AppImage does not start

1. **Is it executable?** `chmod +x Simple.Notes.Desktop_*_amd64.AppImage`
2. **"No suitable fusermount binary found":** install `fuse3` with your package manager, or start it with `--appimage-extract-and-run`.
3. **Ubuntu 22.04, Debian 12 or newer?** Older systems are too old for it.

## Typing Chinese, Japanese or Korean does not work on Linux

1. **AppImage on X11?** Up to v0.18.0 it lacks the modules for fcitx and IBus. Install a newer version, the `.deb`, the `.rpm` or the AUR package.
2. **Any other package?** The app needs the GTK 3 module of your input method. On Debian and Ubuntu that is `fcitx5-frontend-gtk3` or `ibus-gtk3`.
3. **Start the app again** after installing it.

## Scrolling is slow on Linux

The app draws without the graphics card, because WebKitGTK shows an empty window on some systems otherwise. To try it with the graphics card:

```bash
WEBKIT_DISABLE_DMABUF_RENDERER=0 WEBKIT_DISABLE_COMPOSITING_MODE=0 simple-notes-desktop
```

## Windows warns about the installer

The Windows installers are not signed. Windows may say that it protected your PC (**More info → Run anyway**), and a few antivirus engines that judge files purely by machine learning may flag the `.exe`. In v0.17.0 they flagged the installer wrapper (NSIS, supplied by Tauri), while the app inside it was clean on all engines.

If in doubt, check that your file is the one our public build produced:

- Compare its SHA-256 (`Get-FileHash <file>` in PowerShell) with the one shown next to the file on the [release page](https://github.com/notedav/notedav-desktop/releases/latest).
- Verify the signed build provenance with the [GitHub CLI](https://cli.github.com/): `gh attestation verify <file> --repo notedav/notedav-desktop`
  - v0.18.0 and v0.18.1 were built before the repository moved: `gh attestation verify <file> --owner inventory69 --signer-repo inventory69/simple-notes-desktop`
  - v0.17.0 and older have no provenance

If your antivirus flags the file, please [open an issue](https://github.com/notedav/notedav-desktop/issues) with the name of the engine and the detection.

## Reporting a bug

[Open an issue](https://github.com/notedav/notedav-desktop/issues/new) with your app version (Settings → About), your system and the steps that lead to the problem. The activity log contains note titles, so look through it before you post parts of it.
