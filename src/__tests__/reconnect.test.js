import { readFileSync } from 'node:fs';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../services/tauri.js');

import { NotesList } from '../components/NotesList.js';
import { App } from '../main.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';

const page = readFileSync('index.html', 'utf8').match(/<body>([\s\S]*)<\/body>/)[1];
const $ = (id) => document.getElementById(id);

describe('server not reachable at the start', () => {
  let app;
  let connected;

  beforeEach(() => {
    vi.spyOn(console, 'log').mockImplementation(() => {});
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
    document.body.innerHTML = page;
    connected = false;
    tauri.isConnected.mockImplementation(async () => connected);
    tauri.getCredentials.mockResolvedValue({ url: 'http://nas', username: 'u', password: 'p' });
    tauri.getSettings.mockResolvedValue({ sync_folder: 'notes' });
    tauri.connect.mockReset().mockRejectedValue('Network error: timed out');
    noteService.listeners.clear();
    Object.assign(noteService, { notes: [], folders: [], currentFolder: null, firstSyncPending: true });
    app = Object.assign(Object.create(App.prototype), {
      notesList: new NotesList(),
      settingsDialog: { refresh: vi.fn(), connecting: false },
      syncIcon: $('sync-icon'),
      syncLabel: $('sync-label'),
      syncBlockedBanner: $('sync-blocked-banner'),
      online: true,
      syncState: { busy: false, error: null, paused: false, at: 0 },
    });
    noteService.notify();
  });

  it('says so instead of “Syncing…” and connects as soon as it is back', async () => {
    expect($('notes-list').textContent).toContain('Syncing…');
    await app.reconnect();
    expect($('notes-list').textContent).toContain('No notes yet.');
    expect($('sync-label').textContent).toBe('Sync failed');

    tauri.connect.mockImplementation(async () => {
      connected = true;
      return true;
    });
    await app.reconnect();
    await app.reconnect();
    expect(tauri.connect).toHaveBeenCalledTimes(2);
    expect(tauri.connect).toHaveBeenLastCalledWith('http://nas', 'u', 'p', 'notes');
  });

  it('stays out of the way offline and while the settings connect', async () => {
    app.online = false;
    await app.reconnect();
    app.online = true;
    app.settingsDialog.connecting = true;
    await app.reconnect();
    expect(tauri.connect).not.toHaveBeenCalled();
  });

  it('does not report a late failure over a newer connection', async () => {
    tauri.connect.mockImplementation(async () => {
      connected = true;
      throw 'Network error: timed out';
    });
    await app.reconnect();
    expect(app.syncState.error).toBeNull();
  });
});
