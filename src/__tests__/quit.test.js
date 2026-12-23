import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/tauri.js');

import { App } from '../main.js';
import { dialogService } from '../services/DialogService.js';
import * as tauri from '../services/tauri.js';
import { noPageMenu } from '../utils/menu.js';

describe('saving before the app ends', () => {
  let app;

  beforeEach(() => {
    vi.clearAllMocks();
    app = Object.assign(Object.create(App.prototype), { noteEditor: { flush: vi.fn(async () => true) } });
  });

  it('answers only after the open note is saved', async () => {
    let done;
    app.noteEditor.flush.mockReturnValue(new Promise((resolve) => (done = resolve)));
    const answered = app.saveNow(true);
    expect(tauri.noteSaved).not.toHaveBeenCalled();
    done(true);
    await answered;
    expect(tauri.noteSaved).toHaveBeenCalledWith(true);
    expect(dialogService.isOpen).toBe(false);
  });

  it.each([
    ['dialog-cancel-btn', 0],
    ['dialog-confirm-btn', 1],
  ])('asks when the note cannot be saved: %s', async (id, quits) => {
    app.noteEditor.flush.mockResolvedValue(false);
    const asked = app.saveNow(true);
    await vi.waitFor(() => expect(dialogService.isOpen).toBe(true));
    expect(tauri.noteSaved).toHaveBeenCalledWith(false);
    await app.saveNow(true); // noch einmal auf das X: keine zweite Frage
    document.getElementById(id).click();
    await asked;
    expect(tauri.quit).toHaveBeenCalledTimes(quits);
    expect(dialogService.isOpen).toBe(false);
  });

  it('does not ask for an update, that reports the reason itself', async () => {
    app.noteEditor.flush.mockResolvedValue(false);
    await app.saveNow(false);
    expect(tauri.noteSaved).toHaveBeenCalledWith(false);
    expect(dialogService.isOpen).toBe(false);
  });

  it.each([
    [true, 1],
    [false, 0],
  ])('saves when the window loses the focus, autosave %s', (autosave, saves) => {
    app.noteEditor.autosave = autosave;
    app.windowLeft();
    expect(app.noteEditor.flush).toHaveBeenCalledTimes(saves);
  });
});

describe('menu of the WebView', () => {
  it('stays on text and links only', () => {
    document.body.innerHTML =
      '<p id="card">Text</p><a href="https://example.com"><b id="link">x</b></a><textarea id="field"></textarea>';
    document.addEventListener('contextmenu', noPageMenu);
    const shown = (id) =>
      document.getElementById(id).dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    expect(shown('card')).toBe(false);
    expect(shown('link')).toBe(true);
    expect(shown('field')).toBe(true);
    window.getSelection().selectAllChildren(document.getElementById('card'));
    expect(shown('card')).toBe(true);
    window.getSelection().removeAllRanges();
    document.removeEventListener('contextmenu', noPageMenu);
  });
});
