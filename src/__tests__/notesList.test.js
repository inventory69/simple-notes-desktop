import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/tauri.js', () => ({ getNote: vi.fn(async (id) => ({ id })) }));

import { openUrl } from '@tauri-apps/plugin-opener';
import { NotesList } from '../components/NotesList.js';
import noteService from '../services/noteService.js';

const note = (id, updatedAt, extra = {}) => ({
  id,
  title: `Title ${id}`,
  content: `Content ${id}`,
  noteType: 'TEXT',
  createdAt: updatedAt,
  updatedAt,
  syncStatus: 'SYNCED',
  ...extra,
});
const item = (id) => document.querySelector(`.note-item[data-id="${id}"]`);
const ids = () => [...document.querySelectorAll('.note-item')].map((el) => el.dataset.id);

describe('NotesList', () => {
  let list;

  beforeEach(() => {
    vi.useRealTimers();
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
    document.body.innerHTML =
      '<input id="search-input"><button id="list-sort-btn"></button><div id="notes-list"></div>';
    noteService.listeners.clear();
    Object.assign(noteService, { currentFolder: null, trashMode: false, archiveMode: false, folders: [] });
    noteService.notes = [note('a', 3000), note('b', 2000), note('c', 1000)];
    list = new NotesList();
    noteService.notify();
  });

  it('keeps the DOM elements of unchanged notes', () => {
    const before = { a: item('a'), b: item('b'), c: item('c') };

    noteService.updateNoteLocally({ id: 'b', title: 'New title' });

    expect(item('b').textContent).toContain('New title');
    expect(item('a')).toBe(before.a);
    expect(item('c')).toBe(before.c);
    expect(ids()).toEqual(['a', 'b', 'c']);
  });

  it('follows reordering, additions and removals', () => {
    const b = item('b');
    noteService.notes = [note('a', 3000), note('b', 2000), note('c', 9000), note('d', 2500)];
    noteService.notify();
    expect(ids()).toEqual(['c', 'a', 'd', 'b']);
    expect(item('b')).toBe(b);

    noteService.notes = [noteService.notes[1]];
    noteService.notify();
    expect(ids()).toEqual(['b']);
  });

  it('keeps the search results when the data changes', () => {
    list.searchInput.value = 'Title a';
    noteService.notify();
    expect(ids()).toEqual(['a']);
  });

  it('shows the placeholder for an empty search and recovers', () => {
    list.render('nothing like this');
    expect(list.container.textContent).toContain('No notes found');
    list.render('');
    expect(ids()).toEqual(['a', 'b', 'c']);
    expect(list.container.textContent).not.toContain('No notes found');
  });

  it('selects a note on click, also after it was re-rendered', () => {
    noteService.updateNoteLocally({ id: 'b', title: 'New title' });
    item('b').querySelector('.note-item-title').click();
    expect(list.selectedId).toBe('b');
    expect(item('b').classList.contains('selected')).toBe(true);
  });

  it('enters and leaves a folder', () => {
    noteService.folders = [{ name: 'Work' }];
    noteService.notes = [note('a', 3000), note('w', 2000, { folderName: 'Work' })];
    noteService.notify();

    document.querySelector('.folder-card').click();
    expect(ids()).toEqual(['w']);
    document.querySelector('#folder-back-btn').click();
    expect(ids()).toEqual(['a']);
  });

  it('opens preview links externally instead of selecting the note', () => {
    noteService.updateNoteLocally({ id: 'a', content: '[site](https://example.com/)' });
    item('a').querySelector('.note-item-preview a').click();
    expect(openUrl).toHaveBeenCalledWith('https://example.com/');
    expect(list.selectedId).toBeNull();
  });

  it('does not open notes from the trash and returns to the normal list', () => {
    noteService.trashedNotes = [note('t', 1000, { trashedAt: Date.now() })];
    noteService.setTrashMode(true);
    item('t').click();
    expect(list.selectedId).toBeNull();

    noteService.setTrashMode(false);
    expect(ids()).toEqual(['a', 'b', 'c']);
  });

  it('long press starts the selection, a short press does not, even if the item is replaced meanwhile', () => {
    vi.useFakeTimers();
    const fire = (el, type) => el.dispatchEvent(new MouseEvent(type, { bubbles: true, button: 0 }));

    fire(item('b'), 'mousedown');
    noteService.updateNoteLocally({ id: 'b', title: 'Replaced' });
    fire(item('b'), 'mouseup');
    vi.advanceTimersByTime(600);
    expect(list.selectionMode).toBe(false);

    fire(item('b'), 'mousedown');
    vi.advanceTimersByTime(600);
    expect([...list.selectedIds]).toEqual(['b']);
  });
});
