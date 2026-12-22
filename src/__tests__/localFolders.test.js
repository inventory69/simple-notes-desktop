import { readFileSync } from 'node:fs';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/tauri.js');

import { App } from '../main.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';

const page = readFileSync('index.html', 'utf8').match(/<body>([\s\S]*)<\/body>/)[1];
const $ = (id) => document.getElementById(id);

describe('folders an earlier version may have kept from syncing', () => {
  let app;
  let stored;

  const start = (online, ...folders) => {
    noteService.folders = folders.map(([name, localOnly]) => ({ name, localOnly }));
    app.online = online;
    app.checkLocalFolders();
  };

  beforeEach(() => {
    stored = {};
    vi.stubGlobal('localStorage', {
      getItem: (key) => stored[key] ?? null,
      setItem: (key, value) => {
        stored[key] = value;
      },
    });
    document.body.innerHTML = page;
    tauri.listNotes.mockResolvedValue([]);
    tauri.setFolderLocalOnly.mockReset().mockImplementation(async (name, localOnly) => {
      return noteService.folders.map((f) => (f.name === name ? { ...f, localOnly } : f));
    });
    app = Object.assign(Object.create(App.prototype), {
      localFoldersHint: $('local-folders-hint'),
      handleSync: vi.fn(),
    });
  });

  it('asks once there is a server and syncs them all', async () => {
    start(false, ['Work', true], ['Trips', true], ['Recipes', false]);
    expect($('local-folders-hint').hidden).toBe(true);
    start(true, ['Work', true], ['Trips', true], ['Recipes', false]);
    expect($('local-folders-hint').hidden).toBe(false);
    expect($('local-folders-title').textContent).toBe('2 folders are not synced');
    expect($('local-folders-text').textContent).toContain('“Work” and “Trips” stay on this computer.');

    await app.syncLocalFolders();
    expect(tauri.setFolderLocalOnly.mock.calls.map(([name, localOnly]) => [name, localOnly])).toEqual([
      ['Work', false],
      ['Trips', false],
    ]);
    expect(app.handleSync).toHaveBeenCalled();
    expect($('local-folders-hint').hidden).toBe(true);
  });

  it('never asks about folders chosen after the first start', () => {
    start(true);
    start(true, ['Private', true]);
    expect($('local-folders-hint').hidden).toBe(true);
  });

  it('does not ask again after the answer', () => {
    start(true, ['Private', true]);
    app._localFoldersDone();
    start(true, ['Private', true]);
    expect($('local-folders-hint').hidden).toBe(true);
  });
});
