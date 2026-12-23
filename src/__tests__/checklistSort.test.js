import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { byOrder } from '../utils/checklistNesting.js';

vi.mock('codemirror', () => ({ basicSetup: [] }));
vi.mock('@codemirror/state', () => ({ EditorState: { create: vi.fn(() => ({})) } }));
vi.mock('@codemirror/view', () => ({
  keymap: { of: vi.fn(() => []) },
  EditorView: Object.assign(
    class {
      destroy() {}
      focus() {}
    },
    {
      lineWrapping: {},
      contentAttributes: { of: vi.fn(() => []) },
      scrollMargins: { of: vi.fn(() => []) },
      updateListener: { of: vi.fn(() => []) },
    },
  ),
}));
vi.mock('@codemirror/commands', () => ({ undo: vi.fn() }));
vi.mock('@codemirror/lang-markdown', () => ({ markdown: () => [], markdownLanguage: {} }));
vi.mock('@codemirror/language', () => ({
  HighlightStyle: { define: vi.fn(() => ({})) },
  syntaxHighlighting: vi.fn(() => []),
}));
vi.mock('@lezer/highlight', () => ({ tags: new Proxy({}, { get: () => Symbol() }) }));
vi.mock('dompurify', () => ({ default: { sanitize: (h) => h } }));
vi.mock('marked', () => ({
  marked: { parse: (c) => c, parseInline: (c) => c },
  Marked: class {
    use() {
      return this;
    }
    parse(c) {
      return c;
    }
  },
}));
vi.mock('../services/tauri.js');
vi.mock('../services/noteService.js', () => ({
  default: { subscribe: vi.fn(() => vi.fn()), notify: vi.fn(), updateNoteLocally: vi.fn() },
  editedAt: (note) => note.updatedAt,
}));
vi.mock('../services/DialogService.js', () => ({
  dialogService: { confirm: vi.fn(), alert: vi.fn(), error: vi.fn() },
}));

function setupDOM() {
  document.body.innerHTML = `
    <div id="no-note-selected"></div>
    <div id="editor-container" class="hidden">
      <button id="undo-btn"></button>
      <button id="preview-toggle-btn"></button>
      <button id="note-menu-btn"></button>
      <div id="note-notice"></div>
      <textarea id="note-title" class="note-title"></textarea>
      <p id="note-meta"></p>
      <div id="editor"></div>
      <div id="preview"></div>
      <div id="checklist-container" class="checklist-container"></div>
    </div>
  `;
}

describe('NoteEditor — MANUAL sort (Android parity)', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  // Fixture matching ChecklistSortingTest.kt: items have diverged order/originalOrder.
  function makeItems(defs) {
    return defs.map(({ id, text, isChecked, order, originalOrder }) => ({
      id,
      text,
      isChecked,
      order,
      ...(originalOrder !== undefined ? { originalOrder } : {}),
    }));
  }

  it('MANUAL: sorts unchecked before checked, each group by originalOrder', () => {
    // Android fixture: A(origOrder=2), B(origOrder=0), C(origOrder=3), D(origOrder=1)
    // Expected order: B, D, A, C  (unchecked by originalOrder)
    const items = makeItems([
      { id: 'a', text: 'A', isChecked: false, order: 0, originalOrder: 2 },
      { id: 'b', text: 'B', isChecked: false, order: 1, originalOrder: 0 },
      { id: 'c', text: 'C', isChecked: true, order: 2, originalOrder: 3 },
      { id: 'd', text: 'D', isChecked: false, order: 3, originalOrder: 1 },
    ]);

    const sorted = editor.sortChecklistItems(items, 'MANUAL');

    expect(sorted.map((i) => i.text)).toEqual(['B', 'D', 'A', 'C']);
  });

  it('MANUAL: checked group is also sorted by originalOrder', () => {
    const items = makeItems([
      { id: 'x', text: 'X', isChecked: true, order: 0, originalOrder: 5 },
      { id: 'y', text: 'Y', isChecked: true, order: 1, originalOrder: 2 },
      { id: 'z', text: 'Z', isChecked: false, order: 2, originalOrder: 0 },
    ]);

    const sorted = editor.sortChecklistItems(items, 'MANUAL');

    // unchecked first, then checked sorted by originalOrder (Y before X)
    expect(sorted.map((i) => i.text)).toEqual(['Z', 'Y', 'X']);
  });

  it('MANUAL: falls back to order when originalOrder is absent (pre-F04 note)', () => {
    const items = makeItems([
      { id: '1', text: 'first', isChecked: false, order: 0 },
      { id: '2', text: 'second', isChecked: false, order: 1 },
      { id: '3', text: 'third', isChecked: false, order: 2 },
    ]);

    const sorted = editor.sortChecklistItems(items, 'MANUAL');

    expect(sorted.map((i) => i.text)).toEqual(['first', 'second', 'third']);
  });
});

describe('NoteEditor — _renumberOrders', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
    editor.currentNote = {
      id: 'n1',
      noteType: 'CHECKLIST',
      checklistItems: [
        { id: 'a', text: 'A', isChecked: false, order: 99, originalOrder: 42 },
        { id: 'b', text: 'B', isChecked: false, order: 7, originalOrder: 0 },
        { id: 'c', text: 'C', isChecked: true, order: 3, originalOrder: 8 },
      ],
    };
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  it('sets order === originalOrder === sequential index for every item', () => {
    editor._renumberOrders();

    editor.currentNote.checklistItems.forEach((item, i) => {
      expect(item.order).toBe(i);
      expect(item.originalOrder).toBe(i);
    });
  });
});

describe('NoteEditor — _fixPreF04Orders', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  it('derives originalOrder from order when all originalOrder are absent', () => {
    editor.currentNote = {
      id: 'n1',
      noteType: 'CHECKLIST',
      checklistItems: [
        { id: 'a', text: 'A', isChecked: false, order: 0 },
        { id: 'b', text: 'B', isChecked: false, order: 1 },
        { id: 'c', text: 'C', isChecked: false, order: 2 },
      ],
    };

    editor._fixPreF04Orders();

    expect(editor.currentNote.checklistItems[0].originalOrder).toBe(0);
    expect(editor.currentNote.checklistItems[1].originalOrder).toBe(1);
    expect(editor.currentNote.checklistItems[2].originalOrder).toBe(2);
  });

  it('does not overwrite existing originalOrder values', () => {
    editor.currentNote = {
      id: 'n1',
      noteType: 'CHECKLIST',
      checklistItems: [
        { id: 'a', text: 'A', isChecked: false, order: 0, originalOrder: 2 },
        { id: 'b', text: 'B', isChecked: false, order: 1, originalOrder: 0 },
        { id: 'c', text: 'C', isChecked: false, order: 2, originalOrder: 1 },
      ],
    };

    editor._fixPreF04Orders();

    // Not all are 0/null → no change
    expect(editor.currentNote.checklistItems[0].originalOrder).toBe(2);
    expect(editor.currentNote.checklistItems[1].originalOrder).toBe(0);
    expect(editor.currentNote.checklistItems[2].originalOrder).toBe(1);
  });
});

describe('NoteEditor — addChecklistItem', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  function makeNote(items, sort = 'UNCHECKED_FIRST') {
    return { id: 'n1', title: 'T', noteType: 'CHECKLIST', checklistItems: items, checklistSortOption: sort };
  }

  it('inserts as last unchecked item when no afterItemId (UNCHECKED_FIRST)', () => {
    editor.currentNote = makeNote([
      { id: 'a', text: 'Apple', isChecked: false, order: 0, originalOrder: 0 },
      { id: 'b', text: 'Banana', isChecked: true, order: 1, originalOrder: 1 },
    ]);

    const newItem = editor.addChecklistItem();

    expect(editor.currentNote.checklistItems.length).toBe(3);
    expect(newItem).toMatchObject({ text: '', isChecked: false });
    const sorted = editor.sortChecklistItems(editor.currentNote.checklistItems, 'UNCHECKED_FIRST');
    expect(sorted[1]).toMatchObject({ text: '', isChecked: false });
    expect(sorted[2]).toMatchObject({ text: 'Banana', isChecked: true });
  });

  it('inserts as last unchecked item when checked item is first in data array (bug-16)', () => {
    editor.currentNote = makeNote([
      { id: 'a', text: 'Apple', isChecked: true, order: 0, originalOrder: 0 },
      { id: 'b', text: 'Banana', isChecked: false, order: 1, originalOrder: 1 },
      { id: 'c', text: 'Cherry', isChecked: false, order: 2, originalOrder: 2 },
    ]);

    const newItem = editor.addChecklistItem();

    expect(editor.currentNote.checklistItems.length).toBe(4);
    expect(newItem).toMatchObject({ text: '', isChecked: false });
    const sorted = editor.sortChecklistItems(editor.currentNote.checklistItems, 'UNCHECKED_FIRST');
    expect(sorted[2]).toMatchObject({ text: '', isChecked: false });
    expect(sorted[3]).toMatchObject({ text: 'Apple', isChecked: true });
  });

  it('appends to end when no checked items exist', () => {
    editor.currentNote = makeNote([
      { id: 'a', text: 'Apple', isChecked: false, order: 0, originalOrder: 0 },
      { id: 'b', text: 'Banana', isChecked: false, order: 1, originalOrder: 1 },
    ]);

    editor.addChecklistItem();

    expect(editor.currentNote.checklistItems.length).toBe(3);
    expect(editor.currentNote.checklistItems[2]).toMatchObject({ text: '', isChecked: false });
  });

  it('inserts after the given unchecked item when afterItemId provided', () => {
    editor.currentNote = makeNote([
      { id: 'a', text: 'Apple', isChecked: false, order: 0, originalOrder: 0 },
      { id: 'b', text: 'Banana', isChecked: false, order: 1, originalOrder: 1 },
    ]);

    editor.addChecklistItem('a');

    expect(editor.currentNote.checklistItems.length).toBe(3);
    expect(editor.currentNote.checklistItems[1]).toMatchObject({ text: '', isChecked: false });
  });

  it('redirects to before first checked item when afterItemId is a checked item (UNCHECKED_FIRST)', () => {
    editor.currentNote = makeNote([
      { id: 'a', text: 'Apple', isChecked: false, order: 0, originalOrder: 0 },
      { id: 'b', text: 'Banana', isChecked: true, order: 1, originalOrder: 1 },
    ]);

    editor.addChecklistItem('b');

    expect(editor.currentNote.checklistItems.length).toBe(3);
    // New item must land before 'b' (index 1), not after it
    expect(editor.currentNote.checklistItems[1]).toMatchObject({ text: '', isChecked: false });
    expect(editor.currentNote.checklistItems[2].id).toBe('b');
  });

  it('appends to end regardless of checked items for ALPHABETICAL_ASC sort', () => {
    editor.currentNote = makeNote(
      [
        { id: 'a', text: 'Apple', isChecked: false, order: 0, originalOrder: 0 },
        { id: 'b', text: 'Banana', isChecked: true, order: 1, originalOrder: 1 },
      ],
      'ALPHABETICAL_ASC',
    );

    editor.addChecklistItem();

    expect(editor.currentNote.checklistItems.length).toBe(3);
    expect(editor.currentNote.checklistItems[2]).toMatchObject({ text: '', isChecked: false });
  });

  it('returns null and does not mutate for TEXT notes', () => {
    editor.currentNote = { id: 'n2', noteType: 'TEXT', title: 'text', content: '' };

    const result = editor.addChecklistItem();

    expect(result).toBeNull();
  });

  it('returns null when no note is loaded', () => {
    editor.currentNote = null;

    const result = editor.addChecklistItem();

    expect(result).toBeNull();
  });
});

describe('NoteEditor — addChecklistItem shortcut', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
    editor.currentNote = {
      id: 'note-1',
      title: 'Test',
      noteType: 'CHECKLIST',
      checklistItems: [{ id: 'a', text: 'first', isChecked: false, order: 0, originalOrder: 0 }],
      checklistSortOption: 'UNCHECKED_FIRST',
    };
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  it('Ctrl+Enter adds an item when focus is inside checklist-container', () => {
    editor.renderChecklist();
    const checklist = document.getElementById('checklist-container');

    checklist.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true }));

    expect(editor.currentNote.checklistItems.length).toBe(2);
  });

  it('Ctrl+Enter does nothing when focus is outside checklist and title', () => {
    editor.renderChecklist();

    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true }));

    expect(editor.currentNote.checklistItems.length).toBe(1);
  });

  it('Ctrl+Enter does nothing for TEXT notes', () => {
    editor.currentNote = { id: 'n2', noteType: 'TEXT', title: 'text', content: '' };
    const checklist = document.getElementById('checklist-container');

    checklist.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true }));

    expect(editor.currentNote.noteType).toBe('TEXT');
  });
});

describe('NoteEditor — Unterpunkte (Android-Parität)', () => {
  let NoteEditor;
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const mod = await import('../components/NoteEditor.js');
    NoteEditor = mod.NoteEditor;
    editor = new NoteEditor();
    editor.scheduleSave = vi.fn();
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.resetModules();
  });

  const item = (id, isChecked, order, indentationLevel = 0) => ({
    id,
    text: id,
    isChecked,
    order,
    originalOrder: order,
    indentationLevel,
  });
  const rows = () =>
    Array.from(document.querySelectorAll('#checklist-container .checklist-item, .checklist-heading')).map((el) =>
      el.classList.contains('checklist-heading')
        ? '|'
        : `${el.classList.contains('checklist-item-child') ? '-' : ''}${el.dataset.itemId}${el.classList.contains('checked') ? '*' : ''}`,
    );

  it('abgehakter Unterpunkt bleibt beim offenen Oberpunkt über dem Trenner, eingerückt', () => {
    editor.currentNote = {
      id: 'n',
      noteType: 'CHECKLIST',
      checklistSortOption: 'MANUAL',
      checklistItems: [item('A', false, 0), item('a1', true, 1, 1), item('B', true, 2)],
    };
    editor.renderChecklist();
    expect(rows()).toEqual(['A', '-a1*', '|', 'B*']);
    expect(document.querySelector('.checklist-heading').textContent).toBe('1 done');
  });

  it('Oberpunkt abhaken nimmt die Gruppe unter den Trenner mit', () => {
    editor.currentNote = {
      id: 'n',
      noteType: 'CHECKLIST',
      checklistSortOption: 'MANUAL',
      checklistItems: [item('A', false, 0), item('a1', false, 1, 1), item('B', false, 2)],
    };
    editor.renderChecklist();
    const box = document.querySelector('.checklist-item[data-item-id="A"] input[type="checkbox"]');
    box.checked = true;
    box.dispatchEvent(new Event('change'));
    expect(rows()).toEqual(['B', '|', 'A*', '-a1*']);
  });

  it('Tab rückt ein, Shift+Tab rückt aus, Enter erbt die Ebene', () => {
    editor.currentNote = {
      id: 'n',
      noteType: 'CHECKLIST',
      checklistSortOption: 'MANUAL',
      checklistItems: [item('A', false, 0), item('B', false, 1)],
    };
    editor.renderChecklist();
    const textOf = (id) => document.querySelector(`.checklist-item[data-item-id="${id}"] .checklist-item-text`);
    const tab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    textOf('B').setSelectionRange(1, 1);
    textOf('B').dispatchEvent(tab);
    expect(tab.defaultPrevented).toBe(true);
    expect(rows()).toEqual(['A', '-B']);
    expect(document.activeElement).toBe(textOf('B'));
    expect(textOf('B').selectionStart).toBe(1); // Weitertippen landet hinter dem Text

    textOf('B').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    expect(editor.currentNote.checklistItems.map((i) => i.indentationLevel)).toEqual([0, 1, 1]);

    // WebKitGTK meldet Shift+Tab als key "Unidentified", nur `code` nennt die Taste
    textOf('B').dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Unidentified', code: 'Tab', shiftKey: true, bubbles: true }),
    );
    expect(rows().filter((r) => r.includes('B'))).toEqual(['B']);

    // Erste Zeile: Tab bleibt beim Fokuswechsel
    const firstTab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    textOf('A').dispatchEvent(firstTab);
    expect(firstTab.defaultPrevented).toBe(false);
  });

  it('Tab rückt nach der Anzeige ein, nicht nach `order` (abgehakter Eintrag dazwischen)', () => {
    editor.currentNote = {
      id: 'n',
      noteType: 'CHECKLIST',
      checklistSortOption: 'UNCHECKED_FIRST',
      checklistItems: [item('Milch', false, 0), item('Brot', true, 1), item('Eier', false, 2)],
    };
    editor.renderChecklist();
    expect(rows()).toEqual(['Milch', 'Eier', '|', 'Brot*']);
    const textOf = (id) => document.querySelector(`.checklist-item[data-item-id="${id}"] .checklist-item-text`);
    const tab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    textOf('Eier').dispatchEvent(tab);
    expect(tab.defaultPrevented).toBe(true);
    expect(rows()).toEqual(['Milch', '-Eier', '|', 'Brot*']);
    // Gespeicherte Struktur folgt der Anzeige (wie Android: order = Position)
    expect(byOrder(editor.currentNote.checklistItems).map((i) => i.id)).toEqual(['Milch', 'Eier', 'Brot']);

    textOf('Eier').dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Unidentified', code: 'Tab', shiftKey: true, bubbles: true }),
    );
    expect(rows()).toEqual(['Milch', 'Eier', '|', 'Brot*']);
  });

  it('Tab auf einer leeren Zeile löscht sie nicht, wenn der Neuaufbau blur auslöst (Chromium/WebView2)', () => {
    vi.useFakeTimers();
    editor.currentNote = {
      id: 'n',
      noteType: 'CHECKLIST',
      checklistSortOption: 'MANUAL',
      checklistItems: [item('A', false, 0), { ...item('B', false, 1), text: '' }],
    };
    editor.renderChecklist();
    const textB = document.querySelector('.checklist-item[data-item-id="B"] .checklist-item-text');
    textB.focus();
    textB.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
    textB.dispatchEvent(new Event('blur'));
    vi.advanceTimersByTime(300);
    expect(rows()).toEqual(['A', '-B']);
    // Echter Fokusverlust räumt die leere Zeile weiter weg
    document.activeElement.blur();
    vi.advanceTimersByTime(300);
    expect(rows()).toEqual(['A']);
    vi.useRealTimers();
  });

  it('Speichern mit leerem Oberpunkt hängt dessen Unterpunkte nicht an die Gruppe darüber', () => {
    const blank = { ...item('B', false, 1), text: ' ' };
    const saved = editor._sanitizeForSave({
      id: 'n',
      noteType: 'CHECKLIST',
      checklistItems: [item('A', false, 0), blank, item('b1', false, 2, 1)],
    });
    expect(saved.checklistItems.map((i) => [i.id, i.order, i.indentationLevel])).toEqual([
      ['A', 0, 0],
      ['b1', 1, 0],
    ]);
  });
});

describe('NoteEditor — Zeilen bleiben beim Neuzeichnen erhalten', () => {
  let editor;

  beforeEach(async () => {
    setupDOM();
    vi.clearAllMocks();
    const { NoteEditor } = await import('../components/NoteEditor.js');
    editor = new NoteEditor();
    editor.scheduleSave = vi.fn();
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.useRealTimers();
    vi.resetModules();
  });

  const note = (items) => ({
    id: 'n',
    title: 'List',
    noteType: 'CHECKLIST',
    checklistSortOption: 'MANUAL',
    checklistItems: items.map(([id, text, isChecked = false], order) => ({
      id,
      text,
      isChecked,
      order,
      originalOrder: order,
    })),
  });
  const rowOf = (id) => document.querySelector(`.checklist-item[data-item-id="${id}"]`);
  const textOf = (id) => rowOf(id).querySelector('.checklist-item-text');

  it('Abhaken einer anderen Zeile lässt Fokus, Cursor und Elemente stehen', () => {
    editor.loadNote(
      note([
        ['A', 'a'],
        ['B', 'bravo'],
        ['C', 'c'],
      ]),
    );
    const before = [...document.querySelectorAll('.checklist-item')];
    textOf('B').focus();
    textOf('B').setSelectionRange(2, 2);

    const box = rowOf('A').querySelector('input[type="checkbox"]');
    box.checked = true;
    box.dispatchEvent(new Event('change'));

    expect([...document.querySelectorAll('.checklist-item')].map((r) => r.dataset.itemId)).toEqual(['B', 'C', 'A']);
    expect(before.every((r) => r.isConnected)).toBe(true);
    expect(document.activeElement).toBe(textOf('B'));
    expect(textOf('B').selectionStart).toBe(2);
  });

  it('leere Zeile verlassen: die angeklickte Zeile behält den Fokus, Tippen kommt an', () => {
    vi.useFakeTimers();
    editor.loadNote(
      note([
        ['A', 'a'],
        ['B', 'b'],
      ]),
    );
    const added = editor.addChecklistItem('A');
    expect(document.activeElement).toBe(textOf(added.id));

    textOf('B').focus();
    vi.advanceTimersByTime(300);

    expect(rowOf(added.id)).toBeNull();
    expect(document.activeElement).toBe(textOf('B'));
    textOf('B').value = 'b2';
    textOf('B').dispatchEvent(new Event('input'));
    expect(editor.currentNote.checklistItems.find((i) => i.id === 'B').text).toBe('b2');
  });

  it('dieselbe Checkliste neu geladen (Sync): Zeilen und Fokus bleiben, Text wird übernommen', () => {
    editor.loadNote(
      note([
        ['A', 'a'],
        ['B', 'b'],
      ]),
    );
    const rowB = rowOf('B');
    textOf('B').focus();

    editor.loadNote(
      note([
        ['A', 'a from phone'],
        ['B', 'b'],
      ]),
    );

    expect(rowOf('B')).toBe(rowB);
    expect(document.activeElement).toBe(textOf('B'));
    expect(textOf('A').value).toBe('a from phone');
  });

  it('leerer Eintrag: die Zeile unter dem Titel sagt, dass nichts gespeichert wird', () => {
    delete editor.scheduleSave;
    editor.loadNote(note([['A', 'a']]));
    const meta = document.getElementById('note-meta');
    editor.addChecklistItem();
    expect(meta.textContent).toBe('Not saved yet, one item is still empty');
    expect(editor.saveTimeout).toBeNull();

    const added = document.activeElement;
    added.value = 'x';
    added.dispatchEvent(new Event('input'));
    expect(meta.textContent).toBe('Edited just now · 2 open · 0 done');
    expect(editor.saveTimeout).not.toBeNull();
    clearTimeout(editor.saveTimeout);
  });

  it('eine Notiz aus dem Papierkorb lässt sich lesen, aber nicht ändern', () => {
    editor.loadNote({ ...note([['A', 'a']]), trashedAt: 1 });
    expect(rowOf('A').querySelector('input').disabled).toBe(true);
    expect(textOf('A').readOnly).toBe(true);
    expect(document.getElementById('add-checklist-item')).toBeNull();
    expect(editor.addChecklistItem()).toBeNull();
  });
});
