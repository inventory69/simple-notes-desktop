# Setup

The app works without any server: install it and start writing. The second half of this guide is only for syncing with other devices.

## Install

All files are on the page of the [latest release](https://github.com/inventory69/simple-notes-desktop/releases/latest).

### Windows

Run the `.exe` or the `.msi`, both install the same app. You need Windows 10 or 11, 64-bit. If Windows or your antivirus warns about the file, see [Windows warns about the installer](TROUBLESHOOTING.md#windows-warns-about-the-installer).

### Debian, Ubuntu

```bash
sudo apt install ./Simple.Notes.Desktop_*_amd64.deb
```

Debian 12, Ubuntu 22.04 or newer.

### Fedora

```bash
sudo dnf install ./Simple.Notes.Desktop-*.x86_64.rpm
```

### Arch Linux

```bash
yay -S simple-notes-desktop-bin
```

Other ways are in [ARCH_INSTALL.md](ARCH_INSTALL.md).

### AppImage

```bash
chmod +x Simple.Notes.Desktop_*_amd64.AppImage
./Simple.Notes.Desktop_*_amd64.AppImage
```

### Updates

On Windows a notice in the note list tells you about a new version, **Install** does the rest. On Arch the update comes with your AUR helper. For the other Linux packages, install the new file over the old one. An update never touches your notes.

## Server

You need a WebDAV server. If you already use the Android app, skip this part and use the same one.

If you have none, the Android repository contains a small Docker server. The [quick start](https://github.com/inventory69/simple-notes-sync/blob/main/QUICKSTART.md#1-server) there takes a few minutes.

Enter the WebDAV address of your account. The app creates a folder `notes/` below it and keeps everything in there, so do not add it to the address. Examples:

| Server | Address |
|---|---|
| Nextcloud | `https://cloud.example.com/remote.php/dav/files/USERNAME/` |
| ownCloud | `https://cloud.example.com/remote.php/webdav/` |
| Docker server | `http://192.168.1.10:8080/` |

## Connect

1. Open **Settings → Connection**.
2. Enter the address, username and password.
3. The sync folder is `notes`. Change it only if you use another name on your other devices.
4. Click **Connect**.

Nothing changes until the server has answered. After that, notes you already wrote are uploaded and notes on the server are downloaded.

If you change the server or the sync folder later, the app asks whether to take your notes along or to replace them with those on the new server.

### When the app syncs

On start, about five seconds after a change is saved, and every five minutes. The cloud at the bottom of the note list shows the state, a click on it offers **Sync now**. With **Minimize to system tray** (Settings → System) the app keeps syncing when you close the window.

If the server cannot be reached, for example because you are on another network, the app tries again every minute. Your changes wait on this computer.

## HTTP, HTTPS and certificates

Use `http://` only in your home network, because the password travels unencrypted.

Self-signed certificates work without any setup. The app accepts every certificate and does not warn if one has changed. On the way through networks you do not trust, use a VPN to your server.

## Encrypted sync folder

End-to-end encryption is a beta and is turned on or off in the Android app, see [SYNC.md](https://github.com/inventory69/simple-notes-sync/blob/main/docs/SYNC.md#end-to-end-encryption).

When this app finds an encrypted folder, it pauses the sync and shows a notice in the note list. Click **Unlock** and enter the passphrase or the recovery code, once per computer. Changes you made in the meantime are merged. If the text of a note was changed on both sides, you decide.

## Where your notes are

| System | Folder |
|---|---|
| Linux | `~/.local/share/com.inventory69.simple-notes-desktop/` |
| Windows | `%APPDATA%\com.inventory69.simple-notes-desktop\` |

`local.json` holds the notes and folders, `assets/` the pictures. For a backup, close the app and copy the whole folder. It also contains the server password and, for an encrypted sync folder, the key, so keep the copy private.

## Something not working?

See [TROUBLESHOOTING.md](TROUBLESHOOTING.md).
