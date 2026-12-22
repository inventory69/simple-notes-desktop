import { icon } from './icons.js';
import { closeMenu, openPop } from './menu.js';
import { NOTE_COLORS, tint } from './noteColors.js';

/** Farbauswahl für Notizen und Ordner, `done` bekommt den Hex-Wert oder null für „keine Farbe". */
export function pickColor(anchor, current, done, point) {
  const grid = document.createElement('div');
  grid.className = 'hues';
  for (const { name, light } of [{ name: 'No color', light: null }, ...NOTE_COLORS]) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `hue${tint(light).className}`;
    button.style.cssText = tint(light).style;
    button.title = name;
    button.setAttribute('aria-label', name);
    const chosen = current?.toLowerCase() === light?.toLowerCase();
    button.setAttribute('aria-pressed', String(chosen));
    if (!light || chosen) button.innerHTML = icon(light ? 'check' : 'x', 16);
    button.addEventListener('click', () => {
      closeMenu();
      done(light);
    });
    grid.append(button);
  }
  openPop(anchor, [grid], { point, label: 'Color' });
}
