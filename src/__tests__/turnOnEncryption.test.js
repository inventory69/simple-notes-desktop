import { readFileSync } from 'node:fs';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: vi.fn(), writeHtml: vi.fn() }));
vi.mock('../services/tauri.js');

import { App } from '../main.js';
import { dialogService } from '../services/DialogService.js';
import noteService from '../services/noteService.js';
import * as tauri from '../services/tauri.js';

const page = readFileSync('index.html', 'utf8').match(/<body>([\s\S]*)<\/body>/)[1];
const $ = (id) => document.getElementById(id);
const CODE = 'ABCD-EFGH-JKMN-PQRS-TVWX-YZ01';
const PASSPHRASE = 'correct horse';
const OFF = { blocked: null, encrypted: false, undecryptable: 0, migration: null };
const job = (over) => ({ running: true, phase: 'COPY', done: 0, total: 0, error: null, ask: null, ...over });
const open = (over) => ({ ...OFF, blocked: 'e2ee_migrating', migration: job(over) });

const title = (text) =>
  vi.waitFor(() => expect([dialogService.isOpen, $('dialog-title').textContent]).toEqual([true, text]));
const ok = () => $('dialog-confirm-btn').click();
const pressEscape = () => $('universal-dialog').dispatchEvent(new Event('cancel', { cancelable: true }));
const error = (text) => vi.waitFor(() => expect($('dialog-error').textContent).toBe(text));

let app;
let connected;

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
  document.body.innerHTML = page;
  dialogService._last = null;
  connected = true;
  tauri.isConnected.mockImplementation(async () => connected);
  tauri.getCredentials.mockResolvedValue({ url: 'http://nas', username: 'u', password: 'p' });
  tauri.getSettings.mockResolvedValue({ sync_folder: 'work' });
  tauri.connect.mockRejectedValue('Network error: timed out');
  tauri.e2eeStatus.mockResolvedValue(OFF);
  tauri.createRecoveryCode.mockResolvedValue(CODE);
  tauri.startEncryption.mockResolvedValue(null);
  tauri.cancelEncryption.mockResolvedValue(null);
  tauri.continueEncryption.mockResolvedValue('done');
  tauri.sync.mockResolvedValue('done');
  tauri.listNotes.mockResolvedValue([]);
  tauri.listFolders.mockResolvedValue([]);
  noteService.listeners.clear();
  Object.assign(noteService, { notes: [], folders: [], currentFolder: null, firstSyncPending: false });
  // Ohne Konstruktor, der startet die ganze App
  app = Object.assign(Object.create(App.prototype), {
    settingsDialog: { refresh: vi.fn(), showMigration: vi.fn(), hide: vi.fn(), show: vi.fn(), connecting: false },
    notesList: { selectNote: vi.fn() },
    noteEditor: { flush: vi.fn() },
    syncBtn: $('sync-btn'),
    syncIcon: $('sync-icon'),
    syncLabel: $('sync-label'),
    syncBlockedBanner: $('sync-blocked-banner'),
    syncBlockedTitle: $('sync-blocked-title'),
    syncBlockedText: $('sync-blocked-text'),
    syncBlockedProgress: $('sync-blocked-progress'),
    syncBlockedBtn: $('sync-blocked-btn'),
    online: true,
    syncState: { busy: false, error: null, paused: false, at: 0 },
  });
});

describe('turning on encryption', () => {
  const passphrase = async (text = PASSPHRASE) => {
    await title('Turn on encryption');
    $('dialog-input').value = text;
    $('dialog-repeat').value = text;
    ok();
  };
  const code = async (text = CODE) => {
    await title('Your recovery code');
    expect($('recovery-code').textContent).toBe(CODE);
    ok();
    await title('Type the recovery code');
    $('dialog-input').value = text;
    ok();
  };

  it('starts after three dialogs', async () => {
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code(CODE.toLowerCase());
    await done;
    expect(tauri.startEncryption).toHaveBeenCalledTimes(1);
    expect(tauri.startEncryption).toHaveBeenCalledWith(PASSPHRASE, CODE, {});
    expect(tauri.e2eeStatus).toHaveBeenCalled();
    expect(dialogService.isOpen).toBe(false);
  });

  it('does nothing if any of them is left with Escape', async () => {
    let done = app.handleEncryption('turn_on');
    await title('Turn on encryption');
    pressEscape();
    await done;
    expect(tauri.createRecoveryCode).not.toHaveBeenCalled();

    done = app.handleEncryption('turn_on');
    await passphrase();
    await title('Your recovery code');
    pressEscape();
    await done;

    done = app.handleEncryption('turn_on');
    await passphrase();
    await title('Your recovery code');
    ok();
    await title('Type the recovery code');
    pressEscape();
    await done;

    expect(tauri.startEncryption).not.toHaveBeenCalled();
    expect(tauri.sync).not.toHaveBeenCalled();
    expect(dialogService.isOpen).toBe(false);
  });

  it('shows the same code again', async () => {
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await title('Your recovery code');
    ok();
    await title('Type the recovery code');
    $('dialog-other-btn').click();
    await code();
    await done;
    expect(tauri.createRecoveryCode).toHaveBeenCalledTimes(1);
    expect(tauri.startEncryption).toHaveBeenCalledTimes(1);
  });

  it('asks what the backend asks and repeats every answer', async () => {
    tauri.startEncryption
      .mockResolvedValueOnce({ ask: 'replace_leftover', text: 'Old folder.' })
      .mockResolvedValueOnce({ ask: 'skip_missing_images', text: 'Images are missing: "A".' })
      .mockResolvedValueOnce(null);
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code();
    await title('Replace old encrypted notes?');
    ok();
    await title('Continue without these images?');
    expect($('dialog-message').textContent).toContain('"A"');
    ok();
    await done;
    expect(tauri.startEncryption.mock.calls.map((args) => args[2])).toEqual([
      {},
      { replace_leftover: true },
      { replace_leftover: true, skip_missing_images: true },
    ]);
  });

  it('stays off if a question is answered with Escape', async () => {
    tauri.startEncryption.mockResolvedValueOnce({ ask: 'replace_leftover', text: 'Old folder.' });
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code();
    await title('Replace old encrypted notes?');
    pressEscape();
    await done;
    expect(tauri.startEncryption).toHaveBeenCalledTimes(1);
  });

  it('keeps the code dialog open on an error, so the code stays valid', async () => {
    tauri.startEncryption
      .mockRejectedValueOnce(
        'WebDAV error: GET e2ee.json: 301 Moved Permanently to https://nas/dav/work-e2ee/e2ee.json',
      )
      .mockResolvedValueOnce(null);
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code();
    await error(
      'The server redirects to https://nas/dav. Enter that address under “WebDAV server”. Nothing was changed.',
    );
    expect($('dialog-title').textContent).toBe('Type the recovery code');
    ok();
    await done;
    expect(tauri.startEncryption).toHaveBeenCalledTimes(2);
  });

  it('syncs at once if another device was faster, so that “Unlock” appears', async () => {
    tauri.startEncryption.mockRejectedValueOnce('Sync paused: this sync folder is end-to-end encrypted.');
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code();
    await vi.waitFor(() => expect(tauri.sync).toHaveBeenCalledTimes(1));
    pressEscape();
    await done;
  });

  it('shows nothing half started behind the dialog', async () => {
    let finish;
    tauri.startEncryption.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
    const done = app.handleEncryption('turn_on');
    await passphrase();
    await code();
    await vi.waitFor(() => expect(tauri.startEncryption).toHaveBeenCalled());
    app.showMigration(job({ running: false, phase: 'CLAIMED' }));
    expect($('sync-blocked-banner').hidden).toBe(true);
    tauri.e2eeStatus.mockResolvedValue(open({ done: 1, total: 4 }));
    finish(null);
    await done;
    expect($('sync-blocked-banner').hidden).toBe(false);
  });

  it('needs the server before the first dialog', async () => {
    connected = false;
    const done = app.handleEncryption('turn_on');
    await title('Server not reachable');
    ok();
    await done;
    expect(tauri.createRecoveryCode).not.toHaveBeenCalled();
  });

  it('sends to an open conflict first', async () => {
    noteService.notes = [
      { id: 'a', syncStatus: 'DELETED_ON_SERVER' },
      { id: 'b', syncStatus: 'CONFLICT' },
      { id: 'c', syncStatus: 'CONFLICT' },
    ];
    const done = app.handleEncryption('turn_on');
    await title('Resolve the conflicts first');
    expect($('dialog-message').textContent).toContain('2 notes were changed on two devices.');
    ok();
    await done;
    expect(app.notesList.selectNote).toHaveBeenCalledWith('b');
    expect(app.settingsDialog.hide).toHaveBeenCalled();
    expect(tauri.createRecoveryCode).not.toHaveBeenCalled();
  });
});

describe('cancelling', () => {
  it('asks first, with the focus on “Keep going”', async () => {
    const done = app.handleEncryption('cancel');
    await title('Cancel encryption?');
    expect(document.activeElement).toBe($('dialog-cancel-btn'));
    expect(document.activeElement.textContent).toBe('Keep going');
    pressEscape();
    await done;
    expect(tauri.cancelEncryption).not.toHaveBeenCalled();
  });

  it('syncs right afterwards', async () => {
    const done = app.handleEncryption('cancel');
    await title('Cancel encryption?');
    ok();
    await done;
    expect(tauri.cancelEncryption).toHaveBeenCalledWith({});
    expect(tauri.sync).toHaveBeenCalledTimes(1);
  });

  it('drops the state on this computer only after the question about it', async () => {
    tauri.cancelEncryption.mockResolvedValueOnce({ ask: 'only_here', text: 'Network error: timed out' });
    let done = app.handleEncryption('cancel');
    await title('Cancel encryption?');
    ok();
    await title('Cancel only on this computer?');
    expect($('dialog-message').textContent).toContain('“work-e2ee”');
    expect(document.activeElement.textContent).toBe('Keep going');
    pressEscape();
    await done;
    expect(tauri.cancelEncryption).toHaveBeenCalledTimes(1);
    expect(tauri.sync).not.toHaveBeenCalled();

    tauri.cancelEncryption
      .mockResolvedValueOnce({ ask: 'delete_unproven', text: 'Unfinished copy.' })
      .mockResolvedValueOnce({ ask: 'only_here', text: 'Network error: timed out' });
    done = app.handleEncryption('cancel');
    await title('Cancel encryption?');
    ok();
    await title('Delete the unfinished copy?');
    ok();
    await title('Cancel only on this computer?');
    ok();
    await done;
    expect(tauri.cancelEncryption).toHaveBeenLastCalledWith({ delete_unproven: true, only_here: true });
  });

  it('says so if it is too late', async () => {
    tauri.cancelEncryption.mockRejectedValueOnce("It can't be cancelled any more.");
    const done = app.handleEncryption('cancel');
    await title('Cancel encryption?');
    ok();
    await error("It can't be cancelled any more.");
    pressEscape();
    await done;
    expect(tauri.sync).not.toHaveBeenCalled();
  });
});

describe('progress in the list and the footer', () => {
  const label = () => $('sync-label').textContent;

  it('shows both the same and reads the numbers out nowhere', async () => {
    app.showMigration(job({ done: 1, total: 4 }));
    expect(label()).toBe('Encrypting 1 of 4');
    expect($('sync-label').getAttribute('aria-live')).toBe('off');
    expect($('sync-blocked-title').textContent).toBe('Encrypting your notes');
    expect($('sync-blocked-progress').textContent).toContain('Encrypting 1 of 4 files');
    expect($('sync-blocked-progress').getAttribute('aria-live')).toBe('off');
    expect($('sync-blocked-progress').querySelector('progress').value).toBe(1);
    expect($('sync-blocked-btn').hidden).toBe(true);
    expect(app.settingsDialog.showMigration).toHaveBeenCalledWith(job({ done: 1, total: 4 }));

    app.showMigration(job({ running: false, error: 'Network error: timed out' }));
    expect(label()).toBe('Encryption stopped');
    expect($('sync-label').getAttribute('aria-live')).toBe('polite');
    expect($('sync-blocked-progress').hidden).toBe(true);
    expect($('sync-blocked-text').textContent).toContain('could not be reached');
    expect($('sync-blocked-btn').textContent).toBe('Continue');
  });

  it('leaves out the bar’s value as long as there is nothing to count', () => {
    app.showMigration(job({ done: 1, total: 4 }));
    app.showMigration(job({ phase: 'PUBLISH' }));
    expect($('sync-blocked-progress').querySelector('progress').hasAttribute('value')).toBe(false);
  });

  it('does not touch the text for every file', () => {
    app.showMigration(job({ done: 1, total: 4 }));
    const node = $('sync-blocked-title').firstChild;
    app.showMigration(job({ done: 2, total: 4 }));
    expect($('sync-blocked-title').firstChild).toBe(node);
  });

  it('forgets the reason of the last stop as soon as it runs again', () => {
    app.syncState.error = 'Network error: timed out';
    app.showMigration(job({ running: false, error: 'Network error: timed out' }));
    expect(app.syncState.error).not.toBeNull();
    app.showMigration(job({ done: 1, total: 4 }));
    expect(app.syncState.error).toBeNull();
  });

  it('is gone with the job, together with its last error', async () => {
    app.showMigration(job({ running: false, error: 'Network error: timed out' }));
    app.syncState.error = 'Sync paused: this computer is still encrypting this sync folder.';
    app.showMigration(null);
    await vi.waitFor(() => expect($('sync-blocked-banner').hidden).toBe(true));
    expect(label()).toBe('Not synced yet');
  });

  it('explains a server that was already gone at the start', async () => {
    connected = false;
    tauri.e2eeStatus.mockResolvedValue(open({ running: false }));
    await app.refreshSyncBlocked();
    expect(label()).toBe('Encryption paused');
    await app.reconnect();
    expect(label()).toBe('Encryption stopped');
    expect($('sync-blocked-text').textContent).toContain('could not be reached');
  });
});

describe('continuing', () => {
  it('connects first and shows at once that something happens', async () => {
    connected = false;
    tauri.e2eeStatus.mockResolvedValue(open({ running: false, error: 'Network error: timed out' }));
    await app.refreshSyncBlocked();
    let answer;
    tauri.connect.mockImplementation(() => new Promise((_, reject) => (answer = reject)));
    const done = app.handleEncryption('continue');
    expect($('sync-label').textContent).toBe('Encrypting…');
    await vi.waitFor(() => expect(tauri.connect).toHaveBeenCalled());
    answer('Network error: timed out');
    await done;
    expect(tauri.sync).not.toHaveBeenCalled();
    expect($('sync-label').textContent).toBe('Encryption stopped');

    connected = true;
    await app.handleEncryption('continue');
    expect(tauri.sync).toHaveBeenCalledTimes(1);
    expect(tauri.continueEncryption).not.toHaveBeenCalled();
  });

  it('replaces an old folder only after the question', async () => {
    tauri.e2eeStatus.mockResolvedValue(open({ running: false, error: 'Old folder.', ask: 'replace_leftover' }));
    await app.refreshSyncBlocked();
    let done = app.handleEncryption('replace');
    await title('Replace old encrypted notes?');
    expect($('dialog-message').textContent).toContain('Old folder.');
    pressEscape();
    await done;
    expect(tauri.continueEncryption).not.toHaveBeenCalled();
    done = app.handleEncryption('replace');
    await title('Replace old encrypted notes?');
    ok();
    await done;
    expect(tauri.continueEncryption).toHaveBeenCalledWith(true);
  });
});

describe('turning off encryption', () => {
  const ON = { ...OFF, encrypted: true };
  const off = (over) => ({ ...ON, migration: job({ off: true, ...over }) });
  const halted = off({ running: false, error: 'Network error: timed out' });

  beforeEach(() => tauri.e2eeStatus.mockResolvedValue(ON));

  it('asks first, with the focus on “Cancel”', async () => {
    const done = app.handleEncryption('turn_off');
    await title('Turn off encryption?');
    const paragraphs = [...$('dialog-message').children].map((p) => p.textContent);
    expect(paragraphs).toHaveLength(3);
    expect(paragraphs[0]).toContain('stored readable on the server again');
    expect(paragraphs[1]).toContain('Your other devices stop syncing until you confirm there');
    expect(paragraphs[2]).toContain('If this is interrupted, encryption stays on.');
    expect([$('dialog-cancel-btn').textContent, $('dialog-confirm-btn').textContent]).toEqual(['Cancel', 'Turn off']);
    expect(document.activeElement).toBe($('dialog-cancel-btn'));
    expect(tauri.turnOffEncryption).not.toHaveBeenCalled();
    pressEscape();
    await done;
    expect(tauri.turnOffEncryption).not.toHaveBeenCalled();
    expect(tauri.sync).not.toHaveBeenCalled();
  });

  it('waits for the check and then shows the progress', async () => {
    let finish;
    tauri.turnOffEncryption.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
    const done = app.handleEncryption('turn_off');
    await title('Turn off encryption?');
    ok();
    await vi.waitFor(() => expect(tauri.turnOffEncryption).toHaveBeenCalledTimes(1));
    app.showMigration(job({ off: true, phase: 'SOURCE' }));
    expect($('sync-blocked-banner').hidden).toBe(true);
    expect(dialogService.isOpen).toBe(true);
    tauri.e2eeStatus.mockResolvedValue(off({ done: 1, total: 4 }));
    finish();
    await done;
    expect(dialogService.isOpen).toBe(false);
    expect($('sync-blocked-title').textContent).toBe('Turning off encryption');
    expect($('sync-label').textContent).toBe('Decrypting 1 of 4');
    expect(tauri.sync).not.toHaveBeenCalled();
  });

  it('says in the dialog what is in the way', async () => {
    const reason = 'These notes are not uploaded yet: “A”. Sync first, then try again.';
    tauri.turnOffEncryption.mockRejectedValueOnce(reason).mockResolvedValueOnce();
    const done = app.handleEncryption('turn_off');
    await title('Turn off encryption?');
    ok();
    await error(reason);
    ok();
    await done;
    expect(tauri.turnOffEncryption).toHaveBeenCalledTimes(2);
  });

  it('sends to an open conflict first', async () => {
    noteService.notes = [{ id: 'b', syncStatus: 'CONFLICT' }];
    const done = app.handleEncryption('turn_off');
    await title('Resolve the conflicts first');
    expect($('dialog-message').textContent).toBe(
      '1 note was changed on two devices. Decide which version to keep, then turn off encryption.',
    );
    ok();
    await done;
    expect(app.notesList.selectNote).toHaveBeenCalledWith('b');
    expect(tauri.turnOffEncryption).not.toHaveBeenCalled();
  });

  it('needs the server before the question', async () => {
    connected = false;
    const done = app.handleEncryption('turn_off');
    await title('Server not reachable');
    ok();
    await done;
    expect(tauri.turnOffEncryption).not.toHaveBeenCalled();
  });

  it('keeps showing the normal sync after a stop, because it goes on', async () => {
    tauri.e2eeStatus.mockResolvedValue(halted);
    await app.refreshSyncBlocked();
    expect($('sync-blocked-title').textContent).toBe('Encryption is still on');
    expect($('sync-blocked-btn').textContent).toBe('Try again');
    expect($('sync-blocked-btn').className).toBe('btn-primary');
    expect($('sync-label').textContent).toBe('Not synced yet');
    expect(app.syncState.paused).toBe(false);
  });

  it('tries again without the question and shows at once that something happens', async () => {
    tauri.e2eeStatus.mockResolvedValue(halted);
    await app.refreshSyncBlocked();
    let fail;
    tauri.turnOffEncryption.mockImplementation(() => new Promise((_, reject) => (fail = reject)));
    const done = app.handleEncryption('retry_off');
    await vi.waitFor(() => expect(tauri.turnOffEncryption).toHaveBeenCalledTimes(1));
    expect($('sync-label').textContent).toBe('Decrypting…');
    expect(dialogService.isOpen).toBe(false);
    // Den neuen Grund kennt das Backend.
    tauri.e2eeStatus.mockResolvedValue(off({ running: false, error: 'Invalid credentials' }));
    fail('Invalid credentials');
    await done;
    expect($('sync-blocked-text').textContent).toContain('password is wrong');
  });

  it('does not hide that the sync failed, that has nothing to do with it', async () => {
    tauri.e2eeStatus.mockResolvedValue(halted);
    await app.refreshSyncBlocked();
    app._syncFinished('Network error: timed out');
    app.showMigration(null);
    await vi.waitFor(() => expect(app.settingsDialog.refresh).toHaveBeenLastCalledWith());
    expect($('sync-label').textContent).toBe('Sync failed');
  });

  it('is cancelled without a question, nothing is lost by it', async () => {
    tauri.e2eeStatus.mockResolvedValue(halted);
    await app.refreshSyncBlocked();
    tauri.e2eeStatus.mockResolvedValue(ON);
    await app.handleEncryption('cancel');
    expect(dialogService.isOpen).toBe(false);
    expect(tauri.cancelEncryption).toHaveBeenCalledTimes(1);
    expect(tauri.sync).not.toHaveBeenCalled();
    expect($('sync-blocked-banner').hidden).toBe(true);
  });

  it('asks on this computer too if the end was not seen', async () => {
    tauri.encryptedNotesLeft.mockResolvedValue(false);
    const done = app.handleEncryption('leave');
    await title('Was encryption turned off?');
    pressEscape();
    await done;
    expect(tauri.leaveEncryption).not.toHaveBeenCalled();
  });
});

describe('the sync button', () => {
  const label = () => $('sync-label').textContent;

  it('is not done as long as another sync runs', async () => {
    tauri.sync.mockResolvedValue('busy');
    await app.handleSync();
    expect(label()).toBe('Syncing…');
    app._syncFinished(null);
    expect(label()).toBe('Synced just now');
  });

  it('is done if the other sync ended before the answer arrived', async () => {
    tauri.sync.mockImplementation(async () => {
      app._syncFinished(null);
      return 'busy';
    });
    await app.handleSync();
    expect(label()).toBe('Synced just now');
  });

  it('never calls it synced without a connection', async () => {
    tauri.sync.mockResolvedValue('offline');
    await app.handleSync();
    expect(app.syncState).toMatchObject({ busy: false, error: 'Not connected to server', at: 0 });
    expect(label()).toBe('Sync failed');

    app.online = false;
    app.syncState.error = null;
    await app.handleSync();
    expect(app.syncState.error).toBeNull();
    expect(label()).toBe('Offline mode');
  });
});
