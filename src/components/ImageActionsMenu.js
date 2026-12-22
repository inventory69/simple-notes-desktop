import { dialogService } from '../services/DialogService.js';
import { copyImageToClipboard, getImageMetadata } from '../services/tauri.js';
import { icon } from '../utils/icons.js';
import { SIZE_PRESETS } from '../utils/imageAltTokens.js';
import { closeMenu, openPop } from '../utils/menu.js';

const ALIGNS = [
  ['left', 'Left'],
  ['center', 'Centered'],
  ['right', 'Right'],
  ['inline', 'In the text'],
];

function makeButton(html, onClick, className = '') {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = className;
  button.innerHTML = html;
  button.addEventListener('click', onClick);
  return button;
}

/** Knöpfe für die Werte einer Eigenschaft, gedrückt ist der aktuelle. */
function choices(className, values, current, choose) {
  const row = document.createElement('div');
  row.className = className;
  for (const [value, html, label] of values) {
    const button = makeButton(html, () => {
      for (const other of row.children) other.setAttribute('aria-pressed', String(other === button));
      choose(value);
    });
    button.setAttribute('aria-pressed', String(value === current));
    if (label) {
      button.className = 'btn-round';
      button.title = label;
      button.setAttribute('aria-label', label);
    }
    row.append(button);
  }
  return row;
}

/**
 * Menü für ein Bild in der Vorschau: Lage, Größe, Beschreibung, kopieren, Information.
 * Port of Android `ImageActionsMenu.kt`. Jede Änderung gilt sofort.
 * @param {{assetName: string, sizePercent: number, align: string, cleanAlt: string, ordinal: number}} image
 * @param {((image: object) => void)|null} onChange null: nur ansehen, die Notiz ist im Papierkorb oder Archiv
 */
export function showImageMenu(anchor, image, onChange, point) {
  const state = { ...image };
  const change = (part) => {
    Object.assign(state, part);
    onChange(state);
  };

  const nodes = [];
  if (onChange) {
    const box = document.createElement('div');
    box.className = 'image-menu';
    const aligns = ALIGNS.map(([value, label]) => [value, icon(value), label]);
    const sizes = SIZE_PRESETS.map(({ value, label }) => [value, label]);
    box.append(
      choices('image-menu-line', aligns, state.align, (align) => change({ align })),
      choices('segments', sizes, state.sizePercent, (sizePercent) => change({ sizePercent })),
    );
    box.insertAdjacentHTML(
      'beforeend',
      '<label for="image-alt">Description</label><input type="text" id="image-alt" autocomplete="off">',
    );
    const input = box.querySelector('input');
    input.value = state.cleanAlt;
    // Klammern und | sind Teil der Schreibweise ![Text|75%|right](…)
    input.addEventListener('input', () => change({ cleanAlt: input.value.replace(/[[\]|]/g, '') }));
    nodes.push(box);
  }

  const { assetName } = state;
  const copy = makeButton(`${icon('copy', 17)}<span>Copy picture</span>`, () => {
    closeMenu();
    copyImageToClipboard(assetName).catch((error) => {
      console.error('Failed to copy image:', error);
      dialogService.error({ title: 'Copy Image', message: error.message || String(error) });
    });
  });
  const info = makeButton(`${icon('info', 17)}<span>Information</span>`, async () => {
    closeMenu();
    const meta = await getImageMetadata(assetName);
    if (meta) dialogService.imageInfo(meta);
  });
  nodes.push(copy, info);
  openPop(anchor, nodes, { point, label: 'Picture' });
}
