import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/tauri.js');

import { NoteEditor } from '../components/NoteEditor.js';
import { NotesList } from '../components/NotesList.js';
import { App } from '../main.js';
import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';

// Editor, Liste und noteService zusammen auf der echten index.html. Nur das Backend ist ein Map.
const page = readFileSync('index.html', 'utf8').match(/<body>([\s\S]*)<\/body>/)[1];
const $ = (id) => document.getElementById(id);

describe('open note', () => {
  let app;
  let editor;
  let list;
  let store;

  const checklist = (id, text, extra = {}) => ({
    id,
    title: id,
    content: '',
    noteType: 'CHECKLIST',
    checklistItems: [{ id: `${id}-1`, text, isChecked: false, order: 0 }],
    createdAt: 1,
    updatedAt: 1,
    syncStatus: 'SYNCED',
    ...extra,
  });
  const type = (field, value) => {
    field.value = value;
    field.dispatchEvent(new Event('input'));
  };
  const firstItem = () => document.querySelector('.checklist-item-text');
  const notice = () => $('note-notice').textContent;
  const choose = (choice) => document.querySelector(`[data-choice="${choice}"]`).click();
  const cards = () => noteService.getNotes().map((n) => n.id);

  beforeEach(async () => {
    vi.useFakeTimers();
    vi.spyOn(console, 'error').mockImplementation(() => {});
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
    document.body.innerHTML = page;
    Element.prototype.scrollIntoView = () => {};

    store = new Map([checklist('a', 'milk'), checklist('b', 'bread')].map((n) => [n.id, n]));
    let created = 0;
    const active = (n) => !n.trashedAt && !n.archivedAt;
    tauri.listNotes.mockImplementation(async () => [...store.values()].filter(active));
    tauri.listTrash.mockImplementation(async () => [...store.values()].filter((n) => n.trashedAt));
    tauri.listFolders.mockResolvedValue([]);
    tauri.getNote.mockImplementation(async (id) => {
      if (!store.has(id)) throw new Error('Note not found');
      return structuredClone(store.get(id));
    });
    tauri.createNote.mockImplementation(async (title, noteType) => ({
      ...checklist(`new${++created}`, ''),
      title,
      noteType,
      checklistItems: noteType === 'CHECKLIST' ? [] : undefined,
    }));
    tauri.saveNote.mockReset().mockImplementation(async (n) => {
      const saved = { ...structuredClone(n), updatedAt: Date.now(), trashedAt: store.get(n.id)?.trashedAt };
      store.set(n.id, saved);
      return saved;
    });
    tauri.restoreNote.mockImplementation(async (id) => {
      store.get(id).trashedAt = undefined;
      store.get(id).syncStatus = 'PENDING';
    });
    tauri.resolveConflict.mockReset().mockImplementation(async (id, resolution) => {
      const mine = store.get(id);
      const theirs = checklist(id, 'from the phone');
      store.set(id, resolution === 'use_server' ? theirs : { ...mine, syncStatus: 'PENDING' });
    });

    noteService.listeners.clear();
    Object.assign(noteService, { currentFolder: null, trashMode: false, archiveMode: false, unsavedId: null });
    editor = new NoteEditor();
    list = new NotesList();
    app = Object.assign(Object.create(App.prototype), {
      noteEditor: editor,
      notesList: list,
      noteBackBtn: $('note-back-btn'),
      addBtn: $('add-btn'),
    });
    list.onSelect((id) => app.openNote(id));
    editor.onClose(() => list.clearSelection());
    await noteService.reload();
    await list.selectNote('a');
  });

  afterEach(() => {
    editor.clear();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('keeps typed text when the card of the open note is clicked again', async () => {
    type(firstItem(), 'milk and eggs');
    await list.selectNote('a');
    expect(firstItem().value).toBe('milk and eggs');
  });

  it('stays on a note that cannot be saved and says why', async () => {
    tauri.saveNote.mockRejectedValue('IO error: No space left on device (os error 28)');
    type(firstItem(), 'milk and eggs');
    await list.selectNote('b');
    expect(list.selectedId).toBe('a');
    expect(firstItem().value).toBe('milk and eggs');
    expect(notice()).toContain('This note could not be saved');
    expect(notice()).toContain('The disk is full.');

    tauri.saveNote.mockImplementation(async (n) => n);
    choose('retry');
    await vi.waitFor(() => expect(notice()).toBe(''));
    await list.selectNote('b');
    expect(firstItem().value).toBe('bread');
  });

  it('takes over a change from another device, but never over unsaved text', async () => {
    const row = document.querySelector('.checklist-item');
    store.set('a', checklist('a', 'oat milk', { updatedAt: 5 }));
    await editor.refresh();
    expect(firstItem().value).toBe('oat milk');
    expect(document.querySelector('.checklist-item')).toBe(row);

    type(firstItem(), 'typing');
    store.set('a', checklist('a', 'soy milk', { updatedAt: 6, syncStatus: 'CONFLICT' }));
    await editor.refresh();
    expect(firstItem().value).toBe('typing');
    expect(editor.currentNote.updatedAt).toBe(5);
    expect(notice()).toContain('Changed on another device');
  });

  it('resolves a conflict inside the note', async () => {
    store.set('a', checklist('a', 'mine', { syncStatus: 'CONFLICT' }));
    await editor.refresh();
    type(firstItem(), 'mine, just typed');
    choose('keep_mine');
    await vi.waitFor(() => expect(notice()).toBe(''));
    expect(store.get('a').checklistItems[0].text).toBe('mine, just typed');

    store.get('a').syncStatus = 'CONFLICT';
    await editor.refresh();
    type(firstItem(), 'thrown away');
    choose('use_server');
    await vi.waitFor(() => expect(firstItem().value).toBe('from the phone'));
    expect(notice()).toBe('');
    expect(store.get('a').checklistItems[0].text).toBe('from the phone');
  });

  it('keeps the own text when the server version cannot be loaded', async () => {
    store.set('a', checklist('a', 'mine', { syncStatus: 'CONFLICT' }));
    await editor.refresh();
    type(firstItem(), 'mine, just typed');
    tauri.resolveConflict.mockRejectedValue('Network error');
    const error = vi.spyOn(dialogService, 'error').mockResolvedValue(true);
    choose('use_server');
    await vi.waitFor(() => expect(error).toHaveBeenCalled());
    await editor.flush();
    expect(store.get('a').checklistItems[0].text).toBe('mine, just typed');
  });

  it('asks when the open note was deleted elsewhere', async () => {
    Object.assign(store.get('a'), { trashedAt: 5, syncStatus: 'DELETED_ON_SERVER' });
    await editor.refresh();
    expect(notice()).toContain('Deleted on another device');
    choose('keep');
    await vi.waitFor(() => expect(notice()).toBe(''));
    expect(store.get('a').trashedAt).toBeUndefined();
    expect(firstItem().readOnly).toBe(false);

    // Endgültig gelöscht: es gibt sie nur noch im Editor
    store.delete('a');
    await editor.refresh();
    choose('keep');
    await vi.waitFor(() => expect(store.has('a')).toBe(true));

    store.delete('a');
    await editor.refresh();
    choose('discard');
    expect($('editor-container').classList.contains('hidden')).toBe(true);
    expect(store.has('a')).toBe(false);
  });

  it('compares both versions and decides from there', async () => {
    store.get('a').syncStatus = 'CONFLICT';
    await noteService.reload();
    await editor.refresh();
    type(firstItem(), 'milk and eggs');
    tauri.getServerVersion.mockResolvedValue(checklist('a', 'from the phone'));
    const differing = () => [...document.querySelectorAll('.versions .differs')].map((line) => line.textContent);

    choose('compare');
    await vi.waitFor(() => expect(differing()).toEqual(['milk and eggs', 'from the phone']));
    $('dialog-cancel-btn').click();
    await vi.waitFor(() => expect(document.querySelector('[data-choice="compare"]').disabled).toBe(false));
    expect(tauri.resolveConflict).not.toHaveBeenCalled();

    choose('compare');
    await vi.waitFor(() => expect(dialogService.isOpen).toBe(true));
    $('dialog-other-btn').click();
    await vi.waitFor(() => expect(firstItem().value).toBe('from the phone'));
    expect(tauri.resolveConflict).toHaveBeenCalledWith('a', 'use_server');
    expect(notice()).toBe('');
  });

  it('shows a note from the trash without editing and restores it from the bar', async () => {
    store.get('b').trashedAt = 5;
    await list.selectNote('b');
    expect(firstItem().readOnly).toBe(true);
    expect($('note-menu-btn').hidden).toBe(true);
    expect($('restore-btn').textContent).toBe('Restore');
    $('restore-btn').click();
    await vi.waitFor(() => expect(firstItem().readOnly).toBe(false));
    expect($('restore-btn').hidden).toBe(true);
    expect(store.get('b').trashedAt).toBeUndefined();
  });

  it('saves a new note only when something is in it', async () => {
    await app.handleNew('CHECKLIST');
    expect(document.activeElement).toBe($('note-title'));
    expect(cards()).toContain('new1');
    await noteService.reload();
    expect(cards()).toContain('new1');

    await list.selectNote('b');
    expect(cards()).not.toContain('new1');
    expect(tauri.saveNote).not.toHaveBeenCalled();

    await app.handleNew('CHECKLIST');
    type($('note-title'), 'Party');
    await vi.advanceTimersByTimeAsync(5000);
    expect(store.get('new2').title).toBe('Party');
    expect(cards().filter((id) => id === 'new2')).toHaveLength(1);
  });

  it('goes back to the list: saves, drops a blank new note, stays when saving fails', async () => {
    const isOpen = () => !$('editor-container').classList.contains('hidden');
    type(firstItem(), 'milk and eggs');
    await app.closeNote();
    expect(isOpen()).toBe(false);
    expect(store.get('a').checklistItems[0].text).toBe('milk and eggs');
    expect(document.activeElement.dataset.id).toBe('a');

    await app.handleNew('CHECKLIST');
    await app.closeNote();
    expect(cards()).toEqual(['a', 'b']);
    expect(document.activeElement).toBe($('add-btn'));

    await list.selectNote('b');
    tauri.saveNote.mockRejectedValue('IO error: No space left on device (os error 28)');
    type(firstItem(), 'rye bread');
    await app.closeNote();
    expect(isOpen()).toBe(true);
    expect(notice()).toContain('This note could not be saved');
  });

  it('puts a new note into the open folder', async () => {
    noteService.setCurrentFolder('Work');
    await app.handleNew('CHECKLIST');
    type($('note-title'), 'Party');
    await editor.flush();
    expect(store.get('new1').folderName).toBe('Work');
  });

  const press = (target, key) =>
    target.dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true, cancelable: true }));

  it('undoes in the checklist, but not from the search field or behind the settings', async () => {
    type(firstItem(), 'milk and eggs');
    await vi.advanceTimersByTimeAsync(700);
    press($('search-input'), 'z');
    $('main-container').classList.add('show-settings');
    press(document.body, 'z');
    expect(firstItem().value).toBe('milk and eggs');

    $('main-container').classList.remove('show-settings');
    press(document.body, 'z'); // der entfernte Eintrag hatte den Fokus, jetzt hat ihn niemand
    expect(firstItem().value).toBe('milk');
  });

  it('keeps the shortcuts of the text to the text, without the panels of CodeMirror', async () => {
    store.set('t', { ...checklist('t', ''), noteType: 'TEXT', checklistItems: undefined, content: 'one two' });
    await list.selectNote('t');
    press($('search-input'), 'b');
    expect(editor.editorView.state.doc.toString()).toBe('one two');

    const text = document.querySelector('.cm-content');
    for (const key of ['f', 'g']) press(text, key);
    expect(document.querySelector('.cm-panel')).toBeNull();
    press(text, 'i'); // ohne Markierung nur an der Stelle des Cursors, nicht um den ganzen Absatz
    expect(editor.editorView.state.doc.toString()).toBe('**one two');
  });

  it('keeps the focus in the list when an item is removed with the keyboard', async () => {
    const items = ['milk', 'bread', 'tea'].map((text, order) => ({ id: text, text, isChecked: false, order }));
    store.set('c', checklist('c', '', { checklistItems: items }));
    await list.selectNote('c');
    const remove = (id) => document.querySelector(`[data-item-id="${id}"] .checklist-item-delete`).click(); // detail 0
    const focused = () => document.activeElement.closest('.checklist-item')?.dataset.itemId;
    remove('bread');
    expect(focused()).toBe('tea');
    remove('tea');
    expect(focused()).toBe('milk');
    remove('milk');
    expect(document.activeElement.id).toBe('add-checklist-item');
  });
});
