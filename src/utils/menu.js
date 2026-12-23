import { icon } from './icons.js';

/**
 * Das eine schwebende Element für alle Menüs. `popover` bringt Escape, Klick daneben, die oberste
 * Ebene und die Rückgabe des Fokus mit.
 */
let pop = null;
let owner = null;
let open = false;
let closedAt = 0;

/** Für Escape-Kürzel: Das Menü schließt sich selbst, der Rest der App soll dann nichts tun. */
export const menuIsOpen = () => open;

function ensurePop() {
  if (pop?.isConnected) return;
  pop = document.createElement('div');
  pop.id = 'menu';
  pop.className = 'pop';
  pop.setAttribute('popover', 'auto');
  pop.tabIndex = -1;
  pop.addEventListener('beforetoggle', (e) => {
    open = e.newState === 'open';
    if (!open) closedAt = performance.now();
  });
  pop.addEventListener('keydown', (e) => {
    if (e.target.matches('input')) return; // dort bewegen die Pfeiltasten den Cursor
    const buttons = [...pop.querySelectorAll('button')];
    const i = buttons.indexOf(document.activeElement);
    const next = { ArrowDown: i + 1, ArrowRight: i + 1, ArrowUp: Math.max(i, 0) - 1, ArrowLeft: Math.max(i, 0) - 1 }[
      e.key
    ];
    if (next === undefined || buttons.length === 0) return;
    e.preventDefault();
    buttons.at(next % buttons.length).focus();
  });
  document.body.append(pop);
}

export function closeMenu() {
  owner = null;
  if (open) pop.hidePopover();
}

/**
 * Zeigt `nodes` unter `anchor`, oder an `point` ({x, y}) nach einem Rechtsklick.
 * Ein zweiter Klick auf denselben Knopf schließt nur.
 */
export function openPop(anchor, nodes, { point, role = 'dialog', label = '' } = {}) {
  ensurePop();
  // Der Klick auf den Knopf hat das offene Menü eben schon geschlossen
  if (!point && anchor === owner && performance.now() - closedAt < 200) {
    owner = null;
    return;
  }
  if (open) pop.hidePopover();
  owner = anchor;
  pop.setAttribute('role', role);
  pop.setAttribute('aria-label', label || anchor.getAttribute('aria-label') || '');
  pop.replaceChildren(...nodes);
  pop.showPopover?.();
  const at = point ? { left: point.x, top: point.y, bottom: point.y } : anchor.getBoundingClientRect();
  const { width, height } = pop.getBoundingClientRect();
  const below = at.bottom + 6;
  pop.style.left = `${Math.max(8, Math.min(at.left, window.innerWidth - width - 8))}px`;
  pop.style.top = `${below + height + 8 > window.innerHeight ? Math.max(8, at.top - height - 6) : below}px`;
  pop.focus({ preventScroll: true });
}

/**
 * Für `contextmenu`: unterdrückt das Menü der WebView und ruft `show` mit der Mausposition auf.
 * Linux meldet den Rechtsklick schon beim Drücken. Ein sofort geöffnetes Menü schlösse das Loslassen
 * wieder, es zählt als Klick daneben. Über die Menütaste gibt es keine Position.
 */
export function onRightClick(event, show) {
  event.preventDefault();
  const point = event.clientX || event.clientY ? { x: event.clientX, y: event.clientY } : undefined;
  if (event.buttons) window.addEventListener('pointerup', () => setTimeout(() => show(point)), { once: true });
  else show(point);
}

/**
 * Für `contextmenu`: Das Menü der WebView (Zurück, Neu laden, Drucken) gehört nicht in die App. Es bleibt, wo es
 * um Text geht: in Eingabefeldern, auf Markiertem und auf Links.
 */
export function noPageMenu(event) {
  const selection = window.getSelection();
  if (!selection.isCollapsed && selection.getRangeAt(0).intersectsNode(event.target)) return;
  if (!event.target.closest('input, textarea, [contenteditable="true"], a[href]')) event.preventDefault();
}

/**
 * Für `keydown`: Menütaste und Umschalt+F10 öffnen das Menü des Elements mit dem Fokus. WebKitGTK löst dafür
 * kein `contextmenu` aus. Unter Windows kommt es von selbst, dort wäre es doppelt.
 */
export function onMenuKey(event) {
  if (event.key !== 'ContextMenu' && !(event.key === 'F10' && event.shiftKey)) return;
  if (!/linux/i.test(navigator.userAgent)) return;
  event.preventDefault();
  event.target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
}

/**
 * Menü aus Einträgen `{ icon, label, on, bad, run }`, `null` ist ein Abstand.
 * `on` (true/false) macht den Eintrag zur Auswahl mit Haken.
 */
export function openMenu(anchor, entries, point) {
  const nodes = entries.map((entry) => {
    if (!entry) return document.createElement('hr');
    const button = document.createElement('button');
    button.type = 'button';
    if (entry.bad) button.className = 'bad';
    button.setAttribute('role', entry.on === undefined ? 'menuitem' : 'menuitemradio');
    if (entry.on !== undefined) button.setAttribute('aria-checked', String(entry.on));
    button.innerHTML = `${entry.icon ? icon(entry.icon, 17) : ''}<span></span>${entry.on ? icon('check', 16) : ''}`;
    button.querySelector('span').textContent = entry.label;
    button.addEventListener('click', () => {
      closeMenu();
      entry.run();
    });
    return button;
  });
  openPop(anchor, nodes, { point, role: 'menu' });
}
