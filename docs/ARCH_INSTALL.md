# Arch Linux

## AUR

[`simple-notes-desktop-bin`](https://aur.archlinux.org/packages/simple-notes-desktop-bin) installs the released build and updates with your other AUR packages:

```bash
yay -S simple-notes-desktop-bin
```

Without an AUR helper:

```bash
git clone https://aur.archlinux.org/simple-notes-desktop-bin.git
cd simple-notes-desktop-bin
makepkg -si
```

## AppImage

Download the `.AppImage` from the [latest release](https://github.com/inventory69/simple-notes-desktop/releases/latest), then:

```bash
sudo pacman -S --needed fuse3
chmod +x Simple.Notes.Desktop_*_amd64.AppImage
./Simple.Notes.Desktop_*_amd64.AppImage
```

## From source

```bash
sudo pacman -S --needed base-devel git nodejs pnpm rust webkit2gtk-4.1 libappindicator-gtk3 librsvg patchelf
git clone https://github.com/inventory69/simple-notes-desktop.git
cd simple-notes-desktop
pnpm install
pnpm tauri build --no-bundle
./src-tauri/target/release/simple-notes-desktop
```

More about building, in German: [BUILDING.md](../BUILDING.md).
