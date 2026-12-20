import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/noteService.js', () => ({ default: { reload: vi.fn(), getNote: vi.fn() } }));

import { NoteEditor } from '../components/NoteEditor.js';
import { App } from '../main.js';
import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';

describe('switching the encryption with a note open', () => {
  let app;
  let calls;
  let dirty;
  const run = () => calls.push('run');

  beforeEach(() => {
    calls = [];
    dirty = true;
    noteService.reload.mockReset().mockImplementation(async () => calls.push('reload'));
    // Without the constructor, which needs the whole page.
    app = Object.assign(Object.create(App.prototype), {
      _ensureConnected: async () => {},
      noteEditor: {
        currentNote: { id: 'n', updatedAt: 1 },
        isDirty: () => dirty,
        save: async () => {
          calls.push('save');
          dirty = false;
        },
        loadNote: (note) => calls.push(`load ${note.content}`),
      },
    });
  });

  it('saves before and shows the merged text after', async () => {
    noteService.getNote.mockResolvedValue({ id: 'n', updatedAt: 2, content: 'merged' });
    await app._switchEncryption(run);
    expect(calls).toEqual(['save', 'run', 'reload', 'load merged']);
  });

  it('leaves an unchanged or deleted note alone', async () => {
    noteService.getNote.mockResolvedValueOnce({ id: 'n', updatedAt: 1 }).mockRejectedValueOnce('not found');
    await app._switchEncryption(run);
    await app._switchEncryption(run);
    expect(calls.filter((c) => c.startsWith('load'))).toEqual([]);
  });

  it('does not start if the open note cannot be saved', async () => {
    app.noteEditor.save = async () => {};
    await expect(app._switchEncryption(run)).rejects.toThrow('could not be saved');
    expect(calls).toEqual([]);
  });

  it('never puts the conflict dialog over an open one', async () => {
    const conflict = vi.spyOn(dialogService, 'confirmConflictResolve').mockResolvedValue(null);
    const editor = Object.assign(Object.create(NoteEditor.prototype), { currentNote: { id: 'n' } });
    const open = dialogService.confirmAsync({ title: 'T', message: 'M', secret: 'Passphrase', submit: vi.fn() });
    await editor.handleServerConflict();
    expect(conflict).not.toHaveBeenCalled();
    document.getElementById('dialog-cancel-btn').click();
    await open;
    await editor.handleServerConflict();
    expect(conflict).toHaveBeenCalledTimes(1);
  });
});
