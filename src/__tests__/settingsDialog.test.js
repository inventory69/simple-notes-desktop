import { readFileSync } from 'node:fs';
import { openUrl } from '@tauri-apps/plugin-opener';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../services/tauri.js');
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../services/DialogService.js', () => ({
  dialogService: {
    error: vi.fn(),
    confirm: vi.fn(),
    confirmAsync: vi.fn(),
    confirmRemoteTargetChange: vi.fn(),
  },
}));

import { SettingsDialog } from '../components/SettingsDialog.js';
import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';

// Die echte Seite, damit ein Feld, das dort dazukommt, auch hier mitläuft
const page = readFileSync('index.html', 'utf8').match(/<body>([\s\S]*)<\/body>/)[1];
const $ = (id) => document.getElementById(id);
const control = (key) => document.querySelector(`[data-setting="${key}"]`);
const pick = (key, value) => control(key).querySelector(`[data-value="${value}"]`).click();
const pressed = (key) => control(key).querySelector('[aria-pressed="true"]')?.dataset.value;
const type = (id, value) => {
  $(id).value = value;
  $(id).dispatchEvent(new Event('input', { bubbles: true }));
};
const toggle = (id) => $(id).click();
const settled = () => new Promise((r) => setTimeout(r));

const A = { url: 'http://a.local', username: 'admin', password: 'pw' };
const B = 'http://b.local';

describe('settings', () => {
  let stored; // settings.json, wie das Backend es hält
  let creds;
  let dialog;
  let reconnected;

  const online = async () => {
    stored.offline_mode = false;
    creds = { ...A };
    await dialog.show('connection');
  };
  const connect = async (fields = {}) => {
    for (const [id, value] of Object.entries(fields)) type(id, value);
    $('connect-btn').click();
    await vi.waitFor(() => expect($('connection-fields').disabled).toBe(false));
    await settled();
  };
  const status = () => $('connection-status').textContent;

  beforeEach(() => {
    vi.resetAllMocks();
    window.matchMedia.mockReturnValue({ matches: false, addEventListener: vi.fn() });
    vi.spyOn(console, 'error').mockImplementation(() => {});
    openUrl.mockResolvedValue(undefined);
    document.body.innerHTML = page;
    $('main-container').classList.remove('hidden');
    stored = {
      theme: 'nord',
      autosave: true,
      minimize_to_tray: false,
      autostart: false,
      sync_folder: 'notes',
      update_notifications: true,
      default_open_mode: 'edit',
      font_size: 'system',
      offline_mode: true,
      markdown_export: false,
      image_compression_mode: 'compressed',
      default_image_size_percent: 50,
    };
    creds = null;
    tauri.getSettings.mockImplementation(async () => ({ ...stored }));
    tauri.saveSettings.mockImplementation(async (s) => {
      await settled(); // die Platte braucht länger als der nächste Klick
      stored = { ...s };
    });
    tauri.getCredentials.mockImplementation(async () => creds && { ...creds });
    tauri.saveCredentials.mockImplementation(async (c) => {
      creds = { ...c };
    });
    tauri.clearCredentials.mockImplementation(async () => {
      creds = null;
    });
    tauri.getDeviceId.mockResolvedValue('tauri-abc123');
    tauri.getAppVersion.mockResolvedValue('0.1.0');
    tauri.getPlatform.mockResolvedValue('linux');
    tauri.isConnected.mockResolvedValue(true);
    tauri.testConnection.mockResolvedValue(true);
    tauri.connect.mockResolvedValue(true);
    tauri.countUnsynced.mockResolvedValue({ at_risk: 0, local_only: 0 });
    tauri.e2eeCheck.mockResolvedValue({ blocked: null, encrypted: false, undecryptable: 0 });
    tauri.e2eeStatus.mockResolvedValue({ blocked: null, encrypted: false, undecryptable: 0 });
    tauri.listActivityLog.mockResolvedValue([]);
    noteService.firstSyncPending = false;
    dialog = new SettingsDialog();
    reconnected = vi.fn();
    dialog.onReconnect(reconnected);
  });

  describe('opening and closing', () => {
    it('shows the stored settings', async () => {
      Object.assign(stored, { autosave: false, minimize_to_tray: true, default_image_size_percent: 75 });
      await dialog.show();
      expect(dialog.isOpen).toBe(true);
      expect(pressed('theme')).toBe('nord');
      expect(pressed('font_size')).toBe('normal'); // „system" ist gleich groß
      expect(pressed('default_image_size_percent')).toBe('75');
      expect($('autosave-checkbox').checked).toBe(false);
      expect($('tray-checkbox').checked).toBe(true);
      expect($('device-id').textContent).toBe('tauri-abc123');
      expect($('app-version').textContent).toBe('0.1.0');
    });

    it('switches between the pages and remembers the last one', async () => {
      const visible = () =>
        [...document.querySelectorAll('.settings-page:not([hidden])')].map((p) => p.dataset.section);
      await dialog.show();
      expect(visible()).toEqual(['appearance']);
      for (const item of document.querySelectorAll('.settings-nav-item')) {
        item.click();
        expect(visible()).toEqual([item.dataset.section]);
        expect(item.getAttribute('aria-current')).toBe('page');
      }
      dialog.hide();
      await dialog.show();
      expect(visible()).toEqual(['news']);
      expect($('changelog').querySelectorAll('h2').length).toBeGreaterThan(5);
    });

    it('leaves a text field first on Escape, then the settings, and nothing behind them', async () => {
      const behind = vi.fn();
      document.addEventListener('keydown', behind);
      const pressEscape = () =>
        document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await dialog.show('connection');
      $('settings-server-url').focus();
      pressEscape();
      expect(dialog.isOpen).toBe(true);
      expect(document.activeElement).toBe(document.body);
      pressEscape();
      expect(dialog.isOpen).toBe(false);
      expect(behind).not.toHaveBeenCalled();
      document.removeEventListener('keydown', behind);
    });

    it('goes from the page to the categories first in a narrow window', async () => {
      window.matchMedia.mockReturnValue({ matches: true, addEventListener: vi.fn() });
      const onPage = () => $('main-container').classList.contains('show-page');
      const pressEscape = () =>
        document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await dialog.show();
      expect(onPage()).toBe(false);
      document.querySelector('.settings-nav-item[data-section="system"]').click();
      expect(onPage()).toBe(true);
      pressEscape();
      expect(onPage()).toBe(false);
      expect(document.activeElement.dataset.section).toBe('system');
      await dialog.show('connection'); // aus dem Hinweis zur Synchronisation: gleich die Seite
      expect(onPage()).toBe(true);
      $('settings-page-back-btn').click();
      pressEscape();
      expect(dialog.isOpen).toBe(false);
    });

    it('opens links outside of the app', async () => {
      await dialog.show('about');
      document.querySelector('[data-section="about"] a').click();
      expect(openUrl).toHaveBeenCalledWith('https://github.com/inventory69/simple-notes-desktop');
    });
  });

  describe('what applies at once', () => {
    it('saves every change on its own and tells the app', async () => {
      const onChange = vi.fn();
      dialog.onChange(onChange);
      await dialog.show();
      pick('theme', 'dark');
      expect(document.documentElement.dataset.theme).toBe('dark');
      pick('default_image_size_percent', '100');
      toggle('autosave-checkbox');
      await vi.waitFor(() => expect(onChange).toHaveBeenCalledTimes(3));
      expect(stored).toMatchObject({ theme: 'dark', default_image_size_percent: 100, autosave: false });
      expect(onChange).toHaveBeenLastCalledWith(stored);
      expect(pressed('theme')).toBe('dark');
    });

    it('never saves the server, the folder or offline mode along with them', async () => {
      await online();
      type('settings-server-url', 'http://half.typ');
      type('settings-password', 'x');
      type('sync-folder-input', 'other');
      const before = { ...stored };

      // Jede Einstellung der Seite einmal ändern
      const controls = [...document.querySelectorAll('[data-setting]')];
      expect(controls.length).toBeGreaterThan(8);
      for (const el of controls) {
        if (el.type === 'checkbox') el.click();
        else if (el.matches('select')) {
          el.selectedIndex = 1;
          el.dispatchEvent(new Event('change', { bubbles: true }));
        } else el.querySelector('[data-value]:not([aria-pressed="true"])').click();
      }
      await vi.waitFor(() => expect(tauri.saveSettings).toHaveBeenCalledTimes(controls.length));
      await settled();

      for (const el of controls) expect(stored[el.dataset.setting]).not.toBe(before[el.dataset.setting]);
      expect(stored).toMatchObject({ sync_folder: 'notes', offline_mode: false });
      expect(tauri.saveCredentials).not.toHaveBeenCalled();
      expect(tauri.connect).not.toHaveBeenCalled();
      expect($('settings-server-url').value).toBe('http://half.typ');
    });

    it('does not turn a setting back that was changed while the server was switched', async () => {
      await online();
      dialogService.confirmRemoteTargetChange.mockResolvedValue('migrate');
      tauri.connect.mockImplementation(async () => {
        pick('theme', 'dark');
        throw new Error('gone');
      });
      await connect({ 'settings-server-url': B });
      await vi.waitFor(() => expect(stored.theme).toBe('dark'));
      expect(stored.sync_folder).toBe('notes');
      expect(creds).toEqual(A);
    });

    it('applies the tray at once and writes missing Markdown files', async () => {
      await dialog.show();
      toggle('tray-checkbox');
      toggle('markdown-export-checkbox');
      await vi.waitFor(() => expect(tauri.backfillMarkdown).toHaveBeenCalledTimes(1));
      expect(tauri.updateTraySetting).toHaveBeenCalledWith(true);
      toggle('markdown-export-checkbox');
      await vi.waitFor(() => expect(stored.markdown_export).toBe(false));
      await settled();
      expect(tauri.backfillMarkdown).toHaveBeenCalledTimes(1);
    });

    it('says so when a setting cannot be stored, and saves the next one again', async () => {
      await dialog.show();
      tauri.saveSettings.mockRejectedValueOnce('Storage error: disk full');
      toggle('autosave-checkbox');
      await vi.waitFor(() =>
        expect(dialogService.error).toHaveBeenCalledWith(
          expect.objectContaining({
            title: 'Setting not saved',
            message: expect.stringContaining('cannot write to its data folder'),
          }),
        ),
      );
      toggle('autostart-checkbox');
      await vi.waitFor(() => expect(stored.autostart).toBe(true));
    });
  });

  describe('connection', () => {
    it('connects a first server without questions and leaves offline mode', async () => {
      await dialog.show('connection');
      expect(status()).toBe('Not connected');
      await connect({
        'settings-server-url': ' http://first.local/ ',
        'settings-username': 'admin',
        'settings-password': 'pw',
        'sync-folder-input': 'cüst om/',
      });
      expect(dialogService.confirmRemoteTargetChange).not.toHaveBeenCalled();
      expect(tauri.connect).toHaveBeenCalledWith('http://first.local', 'admin', 'pw', 'cstom');
      expect(stored).toMatchObject({ offline_mode: false, sync_folder: 'cstom', theme: 'nord' });
      expect(creds.url).toBe('http://first.local');
      expect(reconnected).toHaveBeenCalledWith({ online: true, switched: false });
      expect($('offline-mode-checkbox').checked).toBe(false);
      expect($('markdown-folder').textContent).toBe('cstom-md');
      expect(status()).toBe('Connected');
    });

    it('stores nothing when the server does not answer, and keeps what was typed', async () => {
      await dialog.show('connection');
      tauri.testConnection.mockRejectedValue('Network error: error sending request for url (http://x)');
      await connect({ 'settings-server-url': 'http://x', 'settings-username': 'u', 'settings-password': 'p' });
      expect(status()).toBe('Could not connect');
      expect($('connection-hint').textContent).toBe('The server could not be reached. Nothing was changed.');
      expect($('settings-server-url').value).toBe('http://x');
      expect(tauri.saveSettings).not.toHaveBeenCalled();
      expect(tauri.saveCredentials).not.toHaveBeenCalled();
      expect(reconnected).not.toHaveBeenCalled();
    });

    it('names the new address when the server redirects there', async () => {
      await dialog.show('connection');
      const typed = { 'settings-server-url': 'http://nas', 'settings-username': 'u', 'settings-password': 'p' };
      for (const [error, hint] of [
        [
          'The server redirects to https://nas.example/dav.',
          'The server redirects to https://nas.example/dav. Enter that address under “WebDAV server”. Nothing was changed.',
        ],
        [
          'The server redirects to a different page, https://nas.example/login.',
          'The server redirects to a different page, https://nas.example/login. Nothing was changed.',
        ],
      ]) {
        tauri.testConnection.mockRejectedValue(error);
        await connect(typed);
        expect($('connection-hint').textContent).toBe(hint);
      }
      expect($('settings-server-url').value).toBe('http://nas'); // nie von selbst übernehmen
      expect(tauri.saveCredentials).not.toHaveBeenCalled();
    });

    it('puts everything back when connecting fails after the check', async () => {
      await dialog.show('connection');
      tauri.connect.mockRejectedValue('WebDAV error: 507');
      await connect({ 'settings-server-url': 'http://x', 'settings-username': 'u', 'settings-password': 'p' });
      expect(stored.offline_mode).toBe(true);
      expect(creds).toBeNull();
      expect(noteService.firstSyncPending).toBe(false);
      expect(status()).toBe('Could not connect');
    });

    it('names what is missing instead of asking the server', async () => {
      await dialog.show('connection');
      $('connect-btn').click();
      expect($('connection-hint').textContent).toContain('address');
      expect(document.activeElement).toBe($('settings-server-url'));
      type('settings-server-url', '192.168.1.20:8080');
      $('connect-btn').click();
      expect($('connection-hint').textContent).toContain('http://');
      type('settings-server-url', 'http://192.168.1.20:8080');
      $('connect-btn').click();
      expect(document.activeElement).toBe($('settings-username'));
      expect(tauri.testConnection).not.toHaveBeenCalled();
    });

    it('marks typed details as not applied', async () => {
      await online();
      await vi.waitFor(() => expect(status()).toBe('Connected'));
      type('settings-password', 'new');
      expect(status()).toBe('Not applied yet');
      type('settings-password', 'pw');
      await vi.waitFor(() => expect(status()).toBe('Connected'));
      dialog.refresh('Network error: x');
      expect(status()).toBe('The last sync failed');
      dialog.refresh('Sync paused: this sync folder is end-to-end encrypted.');
      expect(status()).toBe('Sync is paused');
    });

    it('takes a new password without questions', async () => {
      await online();
      await connect({ 'settings-password': 'new' });
      expect(dialogService.confirmRemoteTargetChange).not.toHaveBeenCalled();
      expect(tauri.connect).toHaveBeenCalledWith(A.url, 'admin', 'new', 'notes');
      expect(creds.password).toBe('new');
    });
  });

  describe('offline mode', () => {
    it('applies at once, for the stored server only', async () => {
      await online();
      type('settings-server-url', 'http://half.typ');
      toggle('offline-mode-checkbox');
      await vi.waitFor(() => expect(reconnected).toHaveBeenCalledWith({ online: false, switched: false }));
      expect(stored).toMatchObject({ offline_mode: true, sync_folder: 'notes' });
      expect(tauri.disconnect).toHaveBeenCalled();

      toggle('offline-mode-checkbox');
      await vi.waitFor(() => expect(reconnected).toHaveBeenCalledWith({ online: true, switched: false }));
      expect(stored.offline_mode).toBe(false);
      expect(creds).toEqual(A);
      expect($('settings-server-url').value).toBe('http://half.typ');
    });

    it('stays on as long as there is no server', async () => {
      await dialog.show('connection');
      toggle('offline-mode-checkbox');
      expect($('offline-mode-checkbox').checked).toBe(true);
      expect(status()).toBe('No server yet');
      expect(document.activeElement).toBe($('settings-server-url'));
      await settled();
      expect(tauri.saveSettings).not.toHaveBeenCalled();
    });
  });

  describe('another server or folder', () => {
    const choose = (choice) => dialogService.confirmRemoteTargetChange.mockResolvedValue(choice);

    it('asks for each kind of change, but not for a slash at the end', async () => {
      await online();
      choose(null);
      await connect({ 'settings-server-url': `${A.url}/` });
      expect(dialogService.confirmRemoteTargetChange).not.toHaveBeenCalled();
      const kinds = [
        [B, 'notes', 'server'],
        [A.url, 'other', 'folder'],
        [B, 'other', 'both'],
      ];
      for (const [url, folder, kind] of kinds) {
        await connect({ 'settings-server-url': url, 'sync-folder-input': folder });
        expect(dialogService.confirmRemoteTargetChange).toHaveBeenLastCalledWith({ kind, atRisk: 0 });
      }
    });

    it('asks in offline mode too: the notes still belong to the old folder', async () => {
      creds = { ...A };
      choose(null);
      await dialog.show('connection');
      await connect({ 'sync-folder-input': 'other' });
      expect(dialogService.confirmRemoteTargetChange).toHaveBeenCalledWith({ kind: 'folder', atRisk: 0 });
      expect(stored).toMatchObject({ offline_mode: true, sync_folder: 'notes' });
    });

    it('changes nothing on cancel', async () => {
      await online();
      choose(null);
      await connect({ 'settings-server-url': B, 'settings-password': 'other' });
      expect($('settings-server-url').value).toBe(A.url);
      expect($('settings-password').value).toBe('pw');
      expect(tauri.saveSettings).not.toHaveBeenCalled();
      expect(tauri.saveCredentials).not.toHaveBeenCalled();
      expect(tauri.migrateToNewTarget).not.toHaveBeenCalled();
      expect(tauri.replaceWithNewTarget).not.toHaveBeenCalled();
      expect(reconnected).not.toHaveBeenCalled();
    });

    it('takes the notes along, with the new target stored first', async () => {
      await online();
      choose('migrate');
      tauri.migrateToNewTarget.mockImplementation(async () => {
        expect(creds.url).toBe(B);
        expect($('main-container').inert).toBe(true);
      });
      await connect({ 'settings-server-url': B });
      expect(tauri.migrateToNewTarget).toHaveBeenCalled();
      expect(tauri.connect).toHaveBeenCalledWith(B, 'admin', 'pw', 'notes');
      expect(tauri.replaceWithNewTarget).not.toHaveBeenCalled();
      expect(reconnected).toHaveBeenCalledWith({ online: true, switched: true });
      expect($('main-container').inert).toBe(false);
    });

    it('leaves the notes alone when the server went away while asking', async () => {
      await online();
      choose('migrate');
      tauri.testConnection.mockResolvedValueOnce(true).mockRejectedValueOnce('Network error: x');
      await connect({ 'settings-server-url': B });
      expect(tauri.migrateToNewTarget).not.toHaveBeenCalled();
      expect(tauri.saveSettings).not.toHaveBeenCalled();
      dialog.refresh('Network error: x'); // der Sync im Hintergrund scheitert auch und verdeckt den Grund nicht
      expect(status()).toBe('Could not connect');
      expect($('main-container').inert).toBe(false);
    });

    it('does not take them along, asking again only for notes that are nowhere else', async () => {
      await online();
      choose('replace');
      await connect({ 'settings-server-url': B });
      expect(dialogService.confirm).not.toHaveBeenCalled();
      expect(tauri.replaceWithNewTarget).toHaveBeenCalledWith(B, 'admin', 'pw', 'notes', null);

      tauri.countUnsynced.mockResolvedValue({ at_risk: 3, local_only: 2 });
      dialogService.confirm.mockResolvedValue(false);
      await connect({ 'settings-server-url': 'http://c.local' });
      expect(dialogService.confirm).toHaveBeenCalledWith(
        expect.objectContaining({ danger: true, message: expect.stringMatching(/^2 notes exist .* were never/) }),
      );
      expect(tauri.replaceWithNewTarget).toHaveBeenCalledTimes(1);
      expect($('settings-server-url').value).toBe(B);
    });

    it('goes back to the old target when the switch fails', async () => {
      await online();
      choose('replace');
      tauri.replaceWithNewTarget.mockRejectedValue('WebDAV error: 500');
      await connect({ 'settings-server-url': B, 'sync-folder-input': 'other' });
      // Der nächste Start darf nicht das Ziel nehmen, zu dem nicht gewechselt wurde
      expect(creds).toEqual(A);
      expect(stored).toMatchObject({ sync_folder: 'notes', offline_mode: false });
      expect($('connection-hint').textContent).toContain('WebDAV error: 500.');
      expect(reconnected).not.toHaveBeenCalled();
    });

    it('asks for the passphrase of an encrypted folder and passes it on', async () => {
      await online();
      choose('replace');
      tauri.e2eeCheck.mockResolvedValue({ blocked: 'e2ee_active', encrypted: false, undecryptable: 0 });
      dialogService.confirmAsync.mockResolvedValueOnce(false);
      await connect({ 'settings-server-url': B });
      expect(tauri.replaceWithNewTarget).not.toHaveBeenCalled();
      expect(tauri.saveSettings).not.toHaveBeenCalled();
      expect($('settings-server-url').value).toBe(A.url);

      dialogService.confirmAsync.mockImplementationOnce(async ({ submit }) => {
        await submit('secret');
        return true;
      });
      await connect({ 'settings-server-url': B });
      expect(tauri.replaceWithNewTarget).toHaveBeenCalledWith(B, 'admin', 'pw', 'notes', 'secret');
      expect(reconnected).toHaveBeenCalledWith({ online: true, switched: true });
    });
  });

  describe('encryption', () => {
    it('offers to unlock the folder and shows the new state afterwards', async () => {
      tauri.e2eeStatus
        .mockResolvedValueOnce({ blocked: 'e2ee_active', encrypted: false, undecryptable: 0 })
        .mockResolvedValue({ blocked: null, encrypted: true, undecryptable: 0 });
      const onAction = vi.fn().mockResolvedValue(undefined);
      dialog.onEncryptionAction(onAction);
      await online();
      await vi.waitFor(() => expect($('encryption-group').hidden).toBe(false));
      expect($('encryption-btn').textContent).toBe('Unlock');
      $('encryption-btn').click();
      await vi.waitFor(() => expect($('encryption-state').textContent).toBe('On'));
      expect(onAction).toHaveBeenCalledWith('unlock');
      expect($('encryption-btn').textContent).toBe('Turn off');
    });

    const job = (over) => ({ running: true, phase: 'COPY', done: 0, total: 0, error: null, ask: null, ...over });
    const migrating = (over) =>
      tauri.e2eeStatus.mockResolvedValue({
        blocked: 'e2ee_migrating',
        encrypted: false,
        undecryptable: 0,
        migration: job(over),
      });
    const buttons = () =>
      ['encryption-cancel-btn', 'encryption-btn'].filter((id) => !$(id).hidden).map((id) => $(id).textContent);

    it('is not shown in offline mode, unless it is still being turned on', async () => {
      await dialog.show('connection');
      await settled();
      expect($('encryption-group').hidden).toBe(true);
      migrating({ running: false });
      dialog.refresh();
      await vi.waitFor(() => expect($('encryption-group').hidden).toBe(false));
      expect($('encryption-text').textContent).toContain('when you turn off offline mode');
      expect(buttons()).toEqual([]);
    });

    it('offers to turn it on', async () => {
      const onAction = vi.fn().mockResolvedValue(undefined);
      dialog.onEncryptionAction(onAction);
      await online();
      await vi.waitFor(() => expect($('encryption-state').textContent).toBe('Off'));
      expect(buttons()).toEqual(['Turn on']);
      $('encryption-btn').click();
      expect(onAction).toHaveBeenCalledWith('turn_on');
    });

    it('follows the progress and keeps the focus on what is left to press', async () => {
      const onAction = vi.fn().mockResolvedValue(undefined);
      dialog.onEncryptionAction(onAction);
      migrating({ running: false, error: 'Network error: timed out' });
      await online();
      await vi.waitFor(() => expect(buttons()).toEqual(['Cancel', 'Continue']));
      expect($('encryption-text').textContent).toContain('Encryption has stopped. The server could not be reached.');
      $('encryption-btn').focus();

      dialog.showMigration(job({ done: 1, total: 4 }));
      expect(buttons()).toEqual(['Cancel']);
      expect(document.activeElement).toBe($('encryption-cancel-btn'));
      expect($('encryption-progress').textContent).toContain('Encrypting 1 of 4 files');
      expect($('encryption-progress').querySelector('progress').value).toBe(1);
      $('encryption-cancel-btn').click();
      expect(onAction).toHaveBeenCalledWith('cancel');

      dialog.showMigration(job({ phase: 'PUBLISH' }));
      expect(buttons()).toEqual([]);
      dialog.showMigration(job({ phase: 'PUBLISH', running: false, error: 'Network error: x' }));
      expect(buttons()).toEqual(['Cancel', 'Continue']);
      dialog.showMigration(job({ phase: null, running: false }));
      expect(buttons()).toEqual(['Cancel']);
    });

    it('offers to turn it off and to dismiss a stop', async () => {
      const onAction = vi.fn().mockResolvedValue(undefined);
      dialog.onEncryptionAction(onAction);
      const on = { blocked: null, encrypted: true, undecryptable: 0, migration: null };
      tauri.e2eeStatus.mockResolvedValue(on);
      await online();
      await vi.waitFor(() => expect(buttons()).toEqual(['Turn off']));
      expect($('encryption-btn').className).toBe('btn-secondary');
      $('encryption-btn').click();
      expect(onAction).toHaveBeenLastCalledWith('turn_off');

      const off = (over) => job({ off: true, ...over });
      dialog.showMigration(off({ done: 1, total: 4 }));
      expect($('encryption-state').textContent).toBe('On');
      expect($('encryption-progress').textContent).toContain('Decrypting 1 of 4 files');
      expect(buttons()).toEqual(['Cancel']);
      dialog.showMigration(off({ phase: 'PUBLISH' }));
      expect(buttons()).toEqual([]);

      tauri.e2eeStatus.mockResolvedValue({ ...on, migration: off({ running: false, error: 'Network error: x' }) });
      dialog.refresh();
      await vi.waitFor(() => expect(buttons()).toEqual(['Cancel', 'Try again']));
      expect($('encryption-text').textContent).toBe(
        'Encryption is still on. The server could not be reached. Try again once it answers.',
      );
      $('encryption-btn').click();
      expect(onAction).toHaveBeenLastCalledWith('retry_off');
      tauri.e2eeStatus.mockResolvedValue(on);
      $('encryption-cancel-btn').focus();
      $('encryption-cancel-btn').click();
      await vi.waitFor(() => expect(buttons()).toEqual(['Turn off']));
      expect(document.activeElement).toBe($('encryption-btn'));
    });

    it('drops the old error of the connection as soon as it runs again', async () => {
      migrating({ running: false, error: 'Network error: timed out' });
      dialog.refresh('Network error: timed out');
      await online();
      await vi.waitFor(() => expect(status()).toBe('The last sync failed'));
      dialog.showMigration(job({ done: 1, total: 4 }));
      await vi.waitFor(() => expect(status()).toBe('Connected'));
    });

    it('takes the reason from the last sync if the job never ran', async () => {
      migrating({ running: false });
      dialog.refresh('Network error: timed out');
      await online();
      await vi.waitFor(() => expect($('encryption-text').textContent).toContain('could not be reached'));
    });
  });

  describe('updates', () => {
    it('are offered on Windows only', async () => {
      await settled();
      expect($('updates-section').hidden).toBe(true);
      tauri.getPlatform.mockResolvedValue('windows');
      document.body.innerHTML = page;
      dialog = new SettingsDialog();
      await vi.waitFor(() => expect($('updates-section').hidden).toBe(false));
      await dialog.show('about');
      tauri.checkForUpdates.mockResolvedValue('0.2.0');
      $('check-updates-btn').click();
      await vi.waitFor(() => expect($('update-status').textContent).toBe('Version 0.2.0 is available'));
      expect($('install-update-btn').hidden).toBe(false);
    });
  });

  it('describes a log entry with its reason', () => {
    expect(dialog._describeActivityEntry({ op: 'CONFLICT', title: 'Note', why: 'if_match_412' })).toBe(
      'Conflict detected: Note (if_match_412)',
    );
    expect(dialog._describeActivityEntry({ op: 'CONFLICT', title: 'Note' })).toBe('Conflict detected: Note');
    expect(dialog._describeActivityEntry({ op: 'CONFLICT', why: 'x' })).toBe('Conflict detected (x)');
  });

  it('follows the system theme and falls back to light', () => {
    const { dataset } = document.documentElement;
    const cases = [
      ['system', false, 'light'],
      ['system', true, 'dark'],
      ['catppuccin-macchiato', false, 'catppuccin-macchiato'],
      ['unknown', true, 'light'],
    ];
    for (const [theme, dark, expected] of cases) {
      dialog._mql = { matches: dark };
      dialog.applyTheme(theme);
      expect(dataset.theme).toBe(expected);
    }
    dataset.desktop = 'kde';
    dialog._mql = { matches: true };
    dialog.applyTheme('system');
    expect([dataset.theme, dataset.mode]).toEqual(['breeze-dark', 'dark']);
    delete dataset.desktop;
  });
});
