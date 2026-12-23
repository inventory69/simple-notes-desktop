import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { expect, it } from 'vitest';

// Das Skript läuft nur im AppImage, unter Windows gibt es keine passende Shell
it.skipIf(process.platform === 'win32')('opens links with the environment the AppImage started with', () => {
  const real = mkdtempSync(join(tmpdir(), 'snd-open-'));
  try {
    // Steht für das echte xdg-open: gibt Argument, Ordner und Umgebung aus
    writeFileSync(join(real, 'xdg-open'), '#!/bin/sh\necho "arg=$1"\necho "cwd=$(pwd)"\nexport -p\n', { mode: 0o755 });
    const app = '/tmp/.mount_test';
    const out = execFileSync(resolve('src-tauri/appimage/xdg-open'), ['https://example.com/?a=1&b=*'], {
      encoding: 'utf8',
      env: {
        APPDIR: app,
        APPIMAGE: '/home/u/app.AppImage',
        PATH: `${app}/usr/bin/:${app}/bin/:${real}:/usr/bin:/bin`,
        LD_LIBRARY_PATH: `${app}/usr/lib/:${app}/usr/lib/x86_64-linux-gnu/:`,
        XDG_DATA_DIRS: `${app}/usr/share/:${app}/usr/share:/usr/share:/opt/my data`,
        PYTHONHOME: `${app}/usr/`,
        GTK_THEME: 'Adwaita:light',
        LANG: 'C',
      },
    });
    expect(out).toContain('arg=https://example.com/?a=1&b=*\n');
    expect(out).toContain('cwd=/\n');
    expect(out).toMatch(/PATH=["']?\S*snd-open-\w+:\/usr\/bin:\/bin/);
    expect(out).toMatch(/XDG_DATA_DIRS=["']?\/usr\/share:\/opt\/my data/);
    expect(out).not.toMatch(/mount_test|LD_LIBRARY_PATH|PYTHONHOME|GTK_THEME|APPIMAGE/);
  } finally {
    rmSync(real, { recursive: true });
  }
});
