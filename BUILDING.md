# Building Simple Notes Desktop

Diese Anleitung beschreibt, wie du Simple Notes Desktop lokal oder automatisiert bauen kannst.

## Voraussetzungen

### Alle Plattformen
- **Node.js** 20+
- **pnpm** 9+
- **Rust** (stable)

### Linux (Debian/Ubuntu)
```bash
sudo apt-get install -y \
  libwebkit2gtk-4.1-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  patchelf \
  libfuse2

# Nur zum Weitergeben des AppImage: Eingabe für Chinesisch, Japanisch und Koreanisch, siehe „AppImage"
sudo apt-get install -y ibus-gtk3 fcitx5-frontend-gtk3
```

### Linux (Arch)
```bash
sudo pacman -S webkit2gtk-4.1 libappindicator-gtk3 librsvg patchelf fuse2
# Für AppImage-Erstellung:
paru -S appimagetool-bin  # oder aus AUR
```

### Windows
- Visual Studio Build Tools 2019+ mit C++ Workload
- WebView2 Runtime (Windows 10/11 hat es standardmäßig)

---

## Lokales Entwickeln

```bash
# Dependencies installieren
pnpm install

# Development-Modus starten
pnpm dev
```

Der `pnpm dev` Befehl setzt automatisch die notwendigen WebKit-Umgebungsvariablen für Linux/Wayland:
- `WEBKIT_DISABLE_DMABUF_RENDERER=1`
- `WEBKIT_DISABLE_COMPOSITING_MODE=1`

Beide schalten die GPU-Darstellung ab. Von außen gesetzte Werte haben Vorrang, zum Vergleichen mit GPU:

```bash
WEBKIT_DISABLE_DMABUF_RENDERER=0 WEBKIT_DISABLE_COMPOSITING_MODE=0 pnpm dev
```

---

## Manuell Bauen

### Standard Build (empfohlen)

```bash
pnpm build
```

Das erstellt alle verfügbaren Pakete für deine Plattform:

| Plattform | Ausgabe |
|-----------|---------|
| Linux | `.deb`, `.rpm`, `.AppImage` |
| Windows | `.msi`, `.exe` |

Die Dateien findest du unter:
```
src-tauri/target/release/bundle/
├── deb/       Simple Notes Desktop_<Version>_amd64.deb
├── rpm/       Simple Notes Desktop-<Version>-1.x86_64.rpm
├── appimage/  Simple Notes Desktop_<Version>_amd64.AppImage
├── msi/       Simple Notes Desktop_<Version>_x64_en-US.msi
└── nsis/      Simple Notes Desktop_<Version>_x64-setup.exe
```

### Raw Build (ohne Wrapper)

Falls du den Build ohne das Wrapper-Script starten willst:

```bash
# Nur Tauri build
pnpm build:raw

# Oder direkt
pnpm tauri build
```

⚠️ **Achtung:** Ohne Wrapper werden die WebKit-Fixes auf Linux nicht gesetzt!

### Nur bestimmte Targets

```bash
# Nur DEB
pnpm tauri build --bundles deb

# Nur RPM
pnpm tauri build --bundles rpm
```

---

## Linux Installation (lokal gebaut)

Nach dem Build kannst du die Pakete direkt installieren:

```bash
# Debian/Ubuntu
sudo apt install ./src-tauri/target/release/bundle/deb/*.deb

# Fedora/RHEL/CentOS
sudo dnf install ./src-tauri/target/release/bundle/rpm/*.rpm
```

Alle Abhängigkeiten werden automatisch durch den Package Manager aufgelöst.

---

## AppImage

`pnpm build` baut es mit, `pnpm build -- --no-appimage` lässt es weg. Zum Weitergeben muss es unter Ubuntu 22.04 gebaut sein wie in der CI, sonst startet es auf älteren Systemen nicht. Wo es geht, sind DEB und RPM die bessere Wahl: Sie sind rund 7 MB groß statt 87 MB und nutzen die Bibliotheken des Systems.

`src-tauri/appimage/xdg-open` liegt im AppImage vor dem echten `xdg-open`, damit Browser und Kalender nicht die Bibliotheken des AppImage laden.

Das AppImage benutzt nur die GTK-Eingabemodule, die beim Bündeln auf dem Rechner installiert sind. Ohne `ibus-gtk3` und `fcitx5-frontend-gtk3` lässt sich darin kein Chinesisch, Japanisch oder Koreanisch tippen.

---

## Automatisierter Build (GitHub Actions)

Ein Tag `v*` startet Prüfungen, Tests und Build für Linux und Windows. Danach liegt ein Release-Entwurf mit allen Dateien auf GitHub.

⚠️ **Nicht von Hand starten** (**Run workflow**), solange die Version schon veröffentlicht ist: Der Schalter „Create a draft release" hat keine Wirkung, der Build legt den Release zur aktuellen Version immer an oder ändert ihn.

### Workflow-Features

- **Multi-Platform:** Baut für Linux (DEB, RPM, AppImage) und Windows (MSI, EXE)
- **Caching:** pnpm store und Rust target werden gecached
- **Artifact-Upload:** Die Dateien jedes Laufs bleiben 14 Tage gespeichert
- **Herkunftsnachweis:** Bei Tags signiert GitHub, dass die Dateien aus diesem Build stammen

---

## Troubleshooting

### Linux: AppImage startet nicht

Es braucht `fusermount` aus dem Paket `fuse3`. Ohne FUSE startet es mit `--appimage-extract-and-run`.

### Windows: WebView2 fehlt

Lade den [WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) herunter.

---

## Versionierung

Die Version steht in sechs Dateien, `pnpm bump <Version>` ändert sie überall.

Bei einem Release vorher den Abschnitt in `CHANGELOG.md` und die Kurzfassung in `changelog-short.txt` schreiben, dann:
```bash
pnpm bump X.Y.Z
git add -A
git commit -m "release: bump version to X.Y.Z"
git tag vX.Y.Z
git push origin main vX.Y.Z
```

Ist der Entwurf veröffentlicht, folgt das AUR-Paket: `pnpm update-aur-sha X.Y.Z`, dann `aur/upload-aur.sh`.

Die Rust-Pakete legt `src-tauri/Cargo.lock` fest. Neuere Versionen kommen nur mit `cargo update` in `src-tauri` und einem eigenen Commit in den Build.

---

## Entwicklungs-Workflow

```
┌─────────────┐     ┌─────────────┐     ┌─────────────┐
│  pnpm dev   │ ──▶ │   Testen    │ ──▶ │ pnpm build  │
└─────────────┘     └─────────────┘     └─────────────┘
                                               │
                                               ▼
                                        ┌─────────────┐
                                        │  git tag    │
                                        │  git push   │
                                        └─────────────┘
                                               │
                                               ▼
                                        ┌─────────────┐
                                        │  GitHub     │
                                        │  Actions    │
                                        └─────────────┘
                                               │
                                               ▼
                                        ┌─────────────┐
                                        │  Release    │
                                        │  Draft      │
                                        └─────────────┘
```
