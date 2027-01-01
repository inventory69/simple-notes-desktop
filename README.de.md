<div align="center">
<img src="src-tauri/icons/128x128@2x.png" width="128" alt="Logo" />
</div>

<h1 align="center">notedav</h1>

<p align="center">Früher Simple Notes Desktop · <a href="https://notedav.com">notedav.com</a></p>

<div align="center">

[![Release](https://img.shields.io/github/v/release/notedav/notedav-desktop?style=for-the-badge&label=Release)](https://github.com/notedav/notedav-desktop/releases/latest)
[![Windows](https://img.shields.io/badge/Windows-10%2B-0078D6?style=for-the-badge)](#installieren)
[![Linux](https://img.shields.io/badge/Linux-x86__64-FCC624?style=for-the-badge&logo=linux&logoColor=black)](#installieren)
[![Lizenz](https://img.shields.io/badge/Lizenz-AGPL_v3-blue?style=for-the-badge&logo=gnu)](LICENSE)
[![Spenden](https://img.shields.io/liberapay/receives/inventory?style=for-the-badge&logo=liberapay&logoColor=white&label=Spenden)](https://liberapay.com/inventory/)

<a href="README.md">English</a> · <strong>Deutsch</strong>

</div>

Quelloffene Notizen und Checklisten für Windows und Linux. Sie funktionieren offline und synchronisieren mit deinem eigenen WebDAV-Server, auf Wunsch Ende-zu-Ende-verschlüsselt (Beta). Kein Konto und keine Cloud nötig, kein Tracking.

Das Gegenstück zur [Android-App](https://github.com/notedav/notedav-android), beide Apps nutzen denselben Ordner auf dem Server. Die App erreicht auch Server, an die eine Web-App nicht herankommt, etwa `localhost` oder `http://192.168.x.x` zu Hause. Ohne Server funktioniert sie genauso.

<p align="center">
  <img src="docs/screenshots/1-overview.png" width="270" alt="Notizliste mit Ordnern neben einer offenen Notiz mit Bild">
  <img src="docs/screenshots/2-editor.png" width="270" alt="Markdown-Editor mit Knöpfen zum Formatieren">
  <img src="docs/screenshots/3-checklist.png" width="270" alt="Checkliste mit Unterpunkten in einem dunklen Theme">
  <img src="docs/screenshots/4-connection.png" width="270" alt="Server-Einstellungen">
  <img src="docs/screenshots/5-themes.png" width="270" alt="Auswahl der Themes">
</p>

Gebaut mit Tauri und Rust, nicht mit Electron: Der `.exe`-Installer für Windows ist kleiner als 5 MB. Die Oberfläche der App gibt es bisher nur auf Englisch.

## Installieren

Die Installer und die App selbst heißen noch Simple Notes Desktop.

- **Windows 10 und 11:** `.exe` oder `.msi` aus dem [neuesten Release](https://github.com/notedav/notedav-desktop/releases/latest). Neue Versionen meldet und installiert die App selbst.
- **Debian, Ubuntu, Fedora:** `.deb` oder `.rpm` aus dem [neuesten Release](https://github.com/notedav/notedav-desktop/releases/latest)
- **Arch Linux:** [`simple-notes-desktop-bin`](https://aur.archlinux.org/packages/simple-notes-desktop-bin) im AUR
- **Anderes Linux:** das `.AppImage` aus dem [neuesten Release](https://github.com/notedav/notedav-desktop/releases/latest)

Die Windows-Installer sind nicht signiert, deshalb kann Windows oder ein Virenscanner warnen. Wie du deine Datei prüfst, steht in der [Fehlersuche](docs/TROUBLESHOOTING.md#windows-warns-about-the-installer).

## Schnellstart

Installieren und losschreiben. Zum Synchronisieren mit anderen Geräten:

1. Du brauchst einen WebDAV-Server. Hast du keinen, richtest du ihn mit Docker in ein paar Minuten ein, siehe [Schnellstart der Android-App](https://github.com/notedav/notedav-android/blob/main/README.de.md#schnellstart).
2. Öffne **Settings → Connection** und trage Adresse, Benutzername und Passwort ein. Nutzt du die Android-App, nimm dieselbe Adresse und denselben Sync-Ordner wie dort.
3. Klicke auf **Connect**. Ab jetzt gleichen sich deine Notizen von selbst ab.

Bei Nextcloud lautet die Adresse `https://cloud.example.com/remote.php/dav/files/BENUTZERNAME/`.

## Alles Weitere

Die Dokumentation gibt es nur auf Englisch, maßgeblich ist die [englische README](README.md). Von dort geht es zur [Einrichtung](docs/SETUP.md), zur [Funktionsliste mit allen Tastenkürzeln](docs/FEATURES.md) und zur [Fehlersuche](docs/TROUBLESHOOTING.md).

Lizenz: [AGPL v3](LICENSE).
