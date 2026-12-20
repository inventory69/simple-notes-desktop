import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/noteService.js', () => ({ default: { saveNote: vi.fn() } }));

import { NoteEditor } from '../components/NoteEditor.js';
import noteService from '../services/noteService.js';

// Nur save() und scheduleSave(), ohne DOM und CodeMirror des Konstruktors.
const editorWith = (note) =>
  Object.assign(Object.create(NoteEditor.prototype), {
    currentNote: note,
    autosave: false,
    syncStatus: {},
    _isDirty: false,
    _edits: 0,
  });

describe('NoteEditor.save', () => {
  let editor;
  let finish;

  beforeEach(() => {
    noteService.saveNote.mockReset();
    noteService.saveNote.mockImplementation(
      (note) =>
        new Promise((resolve, reject) => {
          finish = (error) =>
            error ? reject(error) : resolve({ ...note, updatedAt: 2, contentUpdatedAt: 2, syncStatus: 'PENDING' });
        }),
    );
    editor = editorWith({ id: 'n', title: 'T', content: 'old', noteType: 'TEXT', updatedAt: 1, syncStatus: 'SYNCED' });
  });

  it('writes nothing when nothing changed', async () => {
    await editor.save();
    expect(noteService.saveNote).not.toHaveBeenCalled();
    expect(editor.syncStatus.textContent).toBe('Saved');
  });

  it('saves an edit once', async () => {
    editor.currentNote.content = 'new';
    editor.scheduleSave();
    const saving = editor.save();
    finish();
    await saving;
    await editor.save();
    expect(noteService.saveNote).toHaveBeenCalledTimes(1);
    expect(editor.currentNote).toMatchObject({ content: 'new', updatedAt: 2, syncStatus: 'PENDING' });
  });

  it('keeps and saves text typed while a save is running', async () => {
    editor.currentNote.content = 'first';
    editor.scheduleSave();
    const saving = editor.save();
    editor.currentNote.content = 'first and second';
    editor.scheduleSave();
    finish();
    await saving;
    expect(editor.isDirty()).toBe(true);

    const second = editor.save();
    finish();
    await second;
    expect(noteService.saveNote.mock.calls[1][0].content).toBe('first and second');
    expect(editor.isDirty()).toBe(false);
  });

  it('stays dirty after a failed save', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    editor.scheduleSave();
    const saving = editor.save();
    finish(new Error('disk full'));
    await saving;
    expect(editor.isDirty()).toBe(true);
    expect(editor.syncStatus.textContent).toBe('Save error');
  });
});

describe('Ungespeichertes beim Laden', () => {
  // Der Rest von loadNote braucht DOM und CodeMirror, hier zählt nur, was vorher gesichert wird.
  const load = (editor, note) => {
    try {
      editor.loadNote(note);
    } catch {}
  };
  let editor;

  beforeEach(() => {
    noteService.saveNote.mockReset();
    noteService.saveNote.mockImplementation(async (note) => note);
    editor = editorWith({ id: 'n', title: 'T', content: 'old', noteType: 'TEXT' });
  });

  it('saves a dirty note without a running autosave timer', () => {
    editor.currentNote.content = 'new';
    editor.scheduleSave();
    load(editor, { id: 'other' });
    expect(noteService.saveNote).toHaveBeenCalledWith(expect.objectContaining({ id: 'n', content: 'new' }));
  });

  it('writes nothing for an unchanged note', () => {
    load(editor, { id: 'other' });
    expect(noteService.saveNote).not.toHaveBeenCalled();
  });

  it('takes a color set from the list', () => {
    editor.applyListColor(['x'], '#ff0000');
    expect(editor.currentNote.color).toBeUndefined();
    editor._updateColorBtn = () => {};
    editor.applyListColor(['n'], '#ff0000');
    expect(editor.currentNote.color).toBe('#ff0000');
  });
});
