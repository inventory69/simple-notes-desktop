import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
const { restoreNote, listNotes } = vi.hoisted(() => ({
  restoreNote: vi.fn(async () => {}),
  listNotes: vi.fn(async () => []),
}));
vi.mock('../services/tauri.js', () => ({
  getNote: vi.fn(async (id) => ({ id })),
  restoreNote,
  listTrash: vi.fn(async () => []),
  listNotes,
}));

import { openUrl } from '@tauri-apps/plugin-opener';
import { NotesList } from '../components/NotesList.js';
import noteService from '../services/noteService.js';
import { onMenuKey } from '../utils/menu.js';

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
  let keydown = [];

  beforeEach(() => {
    vi.useRealTimers();
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
    document.body.innerHTML =
      '<button id="folder-back-btn" hidden></button><input id="search-input"><button id="list-sort-btn"></button><div id="notes-list"></div>';
    noteService.listeners.clear();
    Object.assign(noteService, { currentFolder: null, trashMode: false, archiveMode: false, folders: [] });
    noteService.notes = [note('a', 3000), note('b', 2000), note('c', 1000)];
    // Jede Liste hört am document mit, die der vorigen Tests sollen nicht mitreden
    for (const handler of keydown) document.removeEventListener('keydown', handler);
    const listen = vi.spyOn(document, 'addEventListener');
    list = new NotesList();
    keydown = listen.mock.calls.filter(([type]) => type === 'keydown').map(([, handler]) => handler);
    listen.mockRestore();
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
    expect(list.container.textContent).toContain('No notes match “nothing like this”');
    list.render('');
    expect(ids()).toEqual(['a', 'b', 'c']);
    expect(list.container.textContent).not.toContain('No notes match');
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

    const back = document.querySelector('#folder-back-btn');
    list.searchInput.value = 'Title';
    document.querySelector('.folder-card').click();
    expect(ids()).toEqual(['w']);
    expect(back.hidden).toBe(false);
    expect(list.searchInput.placeholder).toBe('Work');
    expect(list.searchInput.value).toBe('');
    back.click();
    expect(ids()).toEqual(['a']);
    expect(back.hidden).toBe(true);
  });

  it('searches all folders from every view and names the folder on the card', () => {
    noteService.folders = [{ name: 'Work' }];
    noteService.notes = [note('a', 3000), note('w', 2000, { folderName: 'Work' })];
    list.searchInput.value = 'title';
    noteService.notify();
    expect(ids()).toEqual(['a', 'w']);
    expect(item('w').textContent).toContain('Work');

    noteService.setCurrentFolder('Work');
    expect(ids()).toEqual(['w']);
    list.searchInput.value = 'title';
    noteService.notify();
    expect(ids()).toEqual(['a', 'w']);
    expect(item('w').textContent).toContain('Work');
  });

  it('uses the first line of a note without a title and never repeats it', () => {
    noteService.notes = [note('a', 1, { title: '', content: '# Milk\n\nand **bread**' })];
    noteService.notify();
    expect(item('a').querySelector('.note-item-title').textContent).toBe('Milk');
    expect(item('a').querySelector('.note-item-preview').textContent).toBe('and bread');
  });

  it('shows up to four checklist items, longer lists end with the number of the rest', () => {
    const items = (n) =>
      Array.from({ length: n }, (_, order) => ({ id: `${order}`, text: `i${order}`, isChecked: false, order }));
    const lines = () => [...item('a').querySelectorAll('.preview-line')].map((el) => el.textContent);
    noteService.notes = [note('a', 1, { noteType: 'CHECKLIST', checklistItems: items(4) })];
    noteService.notify();
    expect(lines()).toEqual(['i0', 'i1', 'i2', 'i3']);
    noteService.notes = [note('a', 1, { noteType: 'CHECKLIST', checklistItems: items(6) })];
    noteService.notify();
    expect(lines()).toEqual(['i0', 'i1', 'i2', '+3 more']);
  });

  it('keeps the focus on a card that is replaced, arrow keys move it', () => {
    item('a').focus();
    noteService.updateNoteLocally({ id: 'a', title: 'New title' });
    expect(document.activeElement).toBe(item('a'));
    item('a').dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    expect(document.activeElement).toBe(item('b'));
    item('b').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(list.selectedId).toBe('b');
  });

  it('escape goes back one step: selection, search, folder', () => {
    const press = () => document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    noteService.setCurrentFolder('Work');
    list.searchInput.value = 'x';
    list.enterSelectionMode();
    press();
    expect(list.selectionMode).toBe(false);
    press();
    expect(list.searchInput.value).toBe('');
    expect(noteService.getCurrentFolder()).toBe('Work');
    press();
    expect(noteService.getCurrentFolder()).toBeNull();
  });

  it('opens preview links externally instead of selecting the note', () => {
    noteService.updateNoteLocally({ id: 'a', content: '[site](https://example.com/)' });
    item('a').querySelector('.note-item-preview a').click();
    expect(openUrl).toHaveBeenCalledWith('https://example.com/');
    expect(list.selectedId).toBeNull();
  });

  it('opens a link externally that stands in for the title', () => {
    openUrl.mockClear();
    noteService.updateNoteLocally({ id: 'a', title: '', content: 'https://example.com/' });
    const link = item('a').querySelector('.note-item-title a');
    const click = new MouseEvent('click', { bubbles: true, cancelable: true });
    link.dispatchEvent(click);
    expect(click.defaultPrevented).toBe(true);
    expect(openUrl).toHaveBeenCalledWith('https://example.com/');
    expect(list.selectedId).toBeNull();
  });

  it('opens notes from the trash, restores them and returns to the normal list', async () => {
    listNotes.mockResolvedValue(noteService.notes);
    noteService.trashedNotes = [note('t', 1000, { trashedAt: Date.now() })];
    noteService.setTrashMode(true);
    item('t').click();
    expect(list.selectedId).toBe('t');
    item('t').querySelector('[data-action="restore"]').click();
    await vi.waitFor(() => expect(restoreNote).toHaveBeenCalledWith('t'));

    noteService.setTrashMode(false);
    expect(ids()).toEqual(['a', 'b', 'c']);
  });

  it('keeps the open note selected when it cannot be saved', async () => {
    list.onSelect(async (id) => id === 'a');
    await list.selectNote('a');
    await list.selectNote('b');
    expect(list.selectedId).toBe('a');
  });

  it('shows image links in code as they are, only real images as a picture', () => {
    const lines = (content) => {
      noteService.updateNoteLocally({ id: 'a', content });
      return [...item('a').querySelectorAll('.preview-line')];
    };
    const link = '![Sun](.assets/x.webp)';

    const [inline, image, after] = lines(`Type \`1. ${link}\` or ${link}\n${link}\nend`);
    expect(inline.querySelector('code').textContent).toBe(`1. ${link}`);
    expect(inline.textContent).toBe(`Type 1. ${link} or Sun`);
    expect(image.querySelector('svg')).not.toBeNull();
    expect(image.textContent).toBe('Sun');
    expect(after.textContent).toBe('end');

    const [, block] = lines(`\`\`\`\n${link}<b>\n\`\`\``);
    expect(block.querySelector('svg')).toBeNull();
    expect(block.querySelector('code').textContent).toBe(`${link}<b>`);

    expect(lines(`\`\`\`\nx\n\`\`\`\n${link}`)).toHaveLength(3);
    noteService.updateNoteLocally({ id: 'a', title: '' });
    expect(lines(`T\n\`\`\`\n\`\`\`\n${link}`).at(-1).querySelector('svg')).not.toBeNull();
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

  it('opens the menu of a folder with the menu key', () => {
    // Nur unter Linux, Windows öffnet das Menü selbst. jsdom nennt sonst das System, auf dem der Test läuft
    const userAgent = vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Linux');
    HTMLElement.prototype.showPopover ??= () => {};
    noteService.folders = [{ name: 'Work' }];
    noteService.notify();
    document.querySelector('.folder-card').addEventListener('keydown', onMenuKey);
    for (const init of [{ key: 'ContextMenu' }, { key: 'F10', shiftKey: true }]) {
      document.getElementById('menu')?.replaceChildren();
      document.querySelector('.folder-card').dispatchEvent(new KeyboardEvent('keydown', { ...init, bubbles: true }));
      expect(document.getElementById('menu')?.textContent).toContain('Rename');
    }
    userAgent.mockRestore();
  });
});
