// Erzeugt alle Icons aus app-icon.svg. 16 px (ICO) und das Tray-Icon kommen aus app-icon-small.svg:
// dort sitzen die Textzeilen genau auf Pixeln, die große Zeichnung verschwimmt so klein.
// Aufruf: node scripts/icons.mjs [Ordner], Standard src-tauri/icons
import { execSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const dir = process.argv[2] ?? 'src-tauri/icons';
const tmp = mkdtempSync(join(tmpdir(), 'icons-'));
execSync(`pnpm tauri icon "${dir}/app-icon.svg" -o "${dir}"`, { stdio: 'inherit' });
execSync(`pnpm tauri icon "${dir}/app-icon-small.svg" -p 16 -p 32 -o "${tmp}"`, { stdio: 'inherit' });
for (const extra of ['android', 'ios', '64x64.png']) rmSync(join(dir, extra), { recursive: true, force: true });
copyFileSync(join(tmp, '32x32.png'), join(dir, 'tray.png'));

// ICO: Kopf 6 Byte, je Ebene 16 Byte (Breite an 0, Länge an 8, Offset an 12), danach die PNGs
const ico = readFileSync(join(dir, 'icon.ico'));
const layers = Array.from({ length: ico.readUInt16LE(4) }, (_, i) => {
  const entry = Buffer.from(ico.subarray(6 + i * 16, 22 + i * 16));
  const start = entry.readUInt32LE(12);
  const small = entry[0] === 16;
  return {
    entry,
    png: small ? readFileSync(join(tmp, '16x16.png')) : ico.subarray(start, start + entry.readUInt32LE(8)),
  };
});
let offset = 6 + layers.length * 16;
for (const { entry, png } of layers) {
  entry.writeUInt32LE(png.length, 8);
  entry.writeUInt32LE(offset, 12);
  offset += png.length;
}
writeFileSync(
  join(dir, 'icon.ico'),
  Buffer.concat([ico.subarray(0, 6), ...layers.map((l) => l.entry), ...layers.map((l) => l.png)]),
);
rmSync(tmp, { recursive: true });
