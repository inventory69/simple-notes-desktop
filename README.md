<div align="center">
<img src="src-tauri/icons/128x128@2x.png" width="128" alt="Logo" />
</div>

<h1 align="center">Simple Notes Desktop</h1>

<div align="center">

[![Release](https://img.shields.io/github/v/release/inventory69/simple-notes-desktop?style=for-the-badge&label=Release)](https://github.com/inventory69/simple-notes-desktop/releases/latest)
[![Windows](https://img.shields.io/badge/Windows-10%2B-0078D6?style=for-the-badge)](#install)
[![Linux](https://img.shields.io/badge/Linux-x86__64-FCC624?style=for-the-badge&logo=linux&logoColor=black)](#install)
[![License](https://img.shields.io/badge/License-AGPL_v3-blue?style=for-the-badge&logo=gnu)](LICENSE)
[![Donate](https://img.shields.io/liberapay/receives/inventory?style=for-the-badge&logo=liberapay&logoColor=white&label=Donate)](https://liberapay.com/inventory/)

<strong>English</strong> · <a href="README.de.md">Deutsch</a>

</div>

Notes for Windows and Linux that work offline and sync with your own WebDAV server. No account, no cloud, no tracking.

This is the desktop companion to [Simple Notes Sync](https://github.com/inventory69/simple-notes-sync) for Android, both apps use the same folder on the server. It also reaches servers a web app cannot, such as `localhost` or `http://192.168.x.x` at home. Without a server it works just as well.

<p align="center">
  <img src="docs/screenshots/1-overview.png" width="820" alt="Note list with folders next to an open note with a picture">
</p>
<p align="center">
  <img src="docs/screenshots/2-editor.png" width="405" alt="Markdown editor with formatting buttons">
  <img src="docs/screenshots/3-checklist.png" width="405" alt="Checklist with sub-items in a dark theme">
  <img src="docs/screenshots/4-connection.png" width="405" alt="Server settings">
  <img src="docs/screenshots/5-themes.png" width="405" alt="Choice of themes">
</p>

## Install

- **Windows 10 and 11:** `.exe` or `.msi` from the [latest release](https://github.com/inventory69/simple-notes-desktop/releases/latest). The app tells you about updates and installs them. If a warning appears, see [antivirus warnings](docs/TROUBLESHOOTING.md#windows-warns-about-the-installer).
- **Debian, Ubuntu, Fedora:** `.deb` or `.rpm` from the [latest release](https://github.com/inventory69/simple-notes-desktop/releases/latest)
- **Arch Linux:** [`simple-notes-desktop-bin`](https://aur.archlinux.org/packages/simple-notes-desktop-bin) in the AUR
- **Other Linux:** the `.AppImage` from the [latest release](https://github.com/inventory69/simple-notes-desktop/releases/latest)

Commands and requirements are in the [setup guide](docs/SETUP.md#install).

## Highlights

- **Your server, no account.** Notes live on your computer and sync over WebDAV with Nextcloud, ownCloud, a NAS or a small Docker server.
- **The same notes as on your phone.** Folders, colors, pins, pictures, archive and trash look and work like in the Android app.
- **No silent overwrites.** If a note changed on two devices, you compare both versions side by side and pick the one that stays.
- **Markdown.** Highlighting while you write, buttons for formatting, tables and pictures, and a preview you can print.
- **Checklists with sub-items.** Drag to sort, drag across the divider to check, sort by open, done or A to Z.
- **End-to-end encryption.** Turn it on here or in the Android app, and unlock it on your other devices with the passphrase or the recovery code. The server only sees encrypted files.
- **Folders that stay here.** Mark a folder as local only and it never leaves this computer.
- **At home on your desktop.** 14 themes, among them Breeze, Catppuccin, Nord and Gruvbox, system tray, autostart, keyboard shortcuts and a layout for narrow windows.

All features and shortcuts: [docs/FEATURES.md](docs/FEATURES.md)

## Quick start

Install the app and start writing. To sync with other devices:

1. Have a WebDAV server ready. If you have none, the [Android quick start](https://github.com/inventory69/simple-notes-sync/blob/main/QUICKSTART.md#1-server) sets one up with Docker in a few minutes.
2. Open **Settings → Connection** and enter the address, username and password. If you use the Android app, enter the same address and sync folder as there.
3. Click **Connect**. From now on your notes sync on their own.

Addresses for Nextcloud and other servers, certificates and encryption are in the [setup guide](docs/SETUP.md).

## What's next

Signed Windows installers are in preparation, see the [code signing policy](#code-signing-policy). Everything else that is open, and the place for your own ideas, is in the [issues](https://github.com/inventory69/simple-notes-desktop/issues).

## Documentation

- [Setup](docs/SETUP.md): installing, connecting a server, certificates, encryption
- [Arch Linux](docs/ARCH_INSTALL.md): AUR, AppImage or from source
- [Features](docs/FEATURES.md): everything the app does, and all shortcuts
- [Troubleshooting](docs/TROUBLESHOOTING.md): ordered checks for the common problems
- [Sync](https://github.com/inventory69/simple-notes-sync/blob/main/docs/SYNC.md): what lands on the server, described in the Android repository
- [Building](BUILDING.md): from source, in German
- [Changelog](CHANGELOG.md)

## Code signing policy

The Windows installers are not signed yet. We are applying to the SignPath Foundation; once the project is accepted, this applies to Windows releases: free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- **Committer, reviewer and approver:** [inventory69](https://github.com/inventory69)
- **What gets signed:** only installers built by [GitHub Actions](https://github.com/inventory69/simple-notes-desktop/actions/workflows/build.yml) from a release tag of this repository. Each release is approved by hand.
- **Privacy:** there is no telemetry. The app only connects to the WebDAV server you enter. On Windows it also asks GitHub for a new version at startup, which you can turn off in the settings, and downloads the update when you install it.

## Contributing

Bug reports and pull requests are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md). If the app is useful to you, you can support it on [Liberapay](https://liberapay.com/inventory/).

## License

GNU Affero General Public License v3.0, see [LICENSE](LICENSE).
