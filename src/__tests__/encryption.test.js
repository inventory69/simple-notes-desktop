import { describe, expect, it } from 'vitest';
import { describeEncryption, encryptionWarning, normalizeCode, questionText } from '../utils/encryption.js';

const state = (over) => ({ blocked: null, encrypted: false, undecryptable: 0, ...over });

describe('encryption state', () => {
  it('should name every reason and only offer what helps', () => {
    expect(encryptionWarning(state({ blocked: 'e2ee_active' })).action).toBe('unlock');
    const gone = encryptionWarning(state({ blocked: 'e2ee_marker_gone' }));
    expect(gone.action).toBe('leave');
    expect(gone.text).toMatch(/Was encryption turned off, here or on another device\?$/);
    const newer = encryptionWarning(state({ blocked: 'e2ee_newer_version' }));
    expect(newer.text).toContain('Update the app');
    expect(newer.action).toBeUndefined();
    const unknown = encryptionWarning(state({ blocked: 'unknown' }));
    expect(unknown.title).toBe('Sync is paused');
    expect(unknown.text).toContain('encrypted');
  });

  it('should count notes that do not decrypt', () => {
    expect(encryptionWarning(state({ undecryptable: 1 })).title).toMatch(/^1 note can/);
    expect(encryptionWarning(state({ undecryptable: 2 })).title).toMatch(/^2 notes can/);
    expect(encryptionWarning(state({ undecryptable: 2 })).paused).toBeUndefined();
  });

  it('should stay quiet while sync runs', () => {
    expect(encryptionWarning(state())).toBeNull();
    expect(describeEncryption(state()).state).toBe('Off');
    expect(describeEncryption(state({ encrypted: true })).state).toBe('On');
  });
});

describe('while encryption is being turned on', () => {
  const job = (over) =>
    state({
      blocked: 'e2ee_migrating',
      migration: { running: true, phase: 'COPY', done: 0, total: 0, error: null, ask: null, ...over },
    });
  const stopped = (error, over) => encryptionWarning(job({ running: false, error, ...over }));

  it('counts files and has a short form for the footer', () => {
    const seen = (over) => {
      const { progress, short, done, total, cancel, action, title } = encryptionWarning(job(over));
      expect(title).toBe('Encrypting your notes');
      expect(action).toBeUndefined();
      return [progress, short, total ? done / total : null, cancel];
    };
    for (const phase of ['PREPARED', 'CLAIMED', 'SOURCE']) {
      expect(seen({ phase })).toEqual(['Preparing the encrypted folder', 'Encrypting…', null, true]);
    }
    expect(seen({ phase: 'COPY' })).toEqual(['Encrypting files', 'Encrypting…', null, true]);
    expect(seen({ phase: 'COPY', done: 85, total: 340 })).toEqual([
      'Encrypting 85 of 340 files',
      'Encrypting 85 of 340',
      0.25,
      true,
    ]);
    expect(seen({ phase: 'VERIFY', done: 340, total: 340 })).toEqual([
      'Checking 340 of 340 files',
      'Checking 340 of 340',
      1,
      true,
    ]);
    expect(seen({ phase: 'PUBLISH' })).toEqual(['Finishing', 'Finishing…', null, false]);
  });

  it('names the reason of a stop and what helps', () => {
    for (const [error, text] of [
      ['Network error: timed out', 'The server could not be reached. This continues by itself once it answers.'],
      [
        'Invalid credentials',
        'The username or password is wrong. Enter the current password under Connection, then choose Connect.',
      ],
      [
        'WebDAV error: PUT http://nas/notes-e2ee-assets/a.png: 423 Locked',
        'The server has locked a file. This continues by itself in a few minutes.',
      ],
      [
        'WebDAV error: PUT http://nas/notes-e2ee/a.json: 507 Insufficient Storage',
        'The server has no space left. The encrypted copy needs as much space again as your notes and images. Free some space, then continue, or cancel.',
      ],
      [
        'WebDAV error: GET e2ee.json: 308 Permanent Redirect to https://nas.example/dav/notes-e2ee/e2ee.json',
        'The server redirects to https://nas.example/dav. Cancel, enter that address under Connection, then turn on encryption again.',
      ],
      [
        'The server redirects to https://nas.example/dav.',
        'The server redirects to https://nas.example/dav. Cancel, enter that address under Connection, then turn on encryption again.',
      ],
      [
        'These files on the server can\'t be read: "A".',
        'These files on the server can\'t be read: "A". Check them there, then continue.',
      ],
      [
        'Storage error: e2ee_migration.json: No space left on device (os error 28)',
        'The disk is full. Free some space on this computer, then continue.',
      ],
      ['WebDAV error: something else', 'WebDAV error: something else.'],
    ]) {
      expect(stopped(error)).toMatchObject({
        title: 'Encryption has stopped',
        short: 'Encryption stopped',
        text,
        action: 'continue',
        label: 'Continue',
        cancel: true,
        paused: true,
      });
      expect(stopped(error).progress).toBeUndefined();
    }
  });

  it('asks before it replaces an old folder', () => {
    const error = 'There is already an encrypted folder on the server.';
    expect(stopped(error, { ask: 'replace_leftover' })).toMatchObject({ text: error, action: 'replace', cancel: true });
  });

  it('can be cancelled in the last phase only after a stop', () => {
    expect(stopped('Network error: x', { phase: 'PUBLISH' }).cancel).toBe(true);
  });

  it('takes the reason from the last sync if the job never ran', () => {
    const waiting = { title: 'Encryption is not finished yet', short: 'Encryption paused', action: 'continue' };
    expect(stopped(null)).toMatchObject({ ...waiting, text: 'It continues as soon as the server answers.' });
    const view = (syncError) => encryptionWarning(job({ running: false }), syncError);
    expect(view('Sync paused: this computer is still encrypting this sync folder.')).toMatchObject(waiting);
    expect(view('Network error: timed out').text).toContain('could not be reached');
  });

  it('only offers to cancel if the saved progress is unreadable', () => {
    const view = stopped(null, { phase: null });
    expect(view.title).toBe('Encryption can’t continue');
    expect(view).toMatchObject({ action: 'cancel', label: 'Cancel' });
    expect(view.cancel).toBeFalsy();
  });

  it('is shown in offline mode without buttons, the rest is not', () => {
    const view = describeEncryption(job({ running: false }), { offline: true });
    expect(view.text).toBe('It continues when you turn off offline mode.');
    expect(view.action).toBeUndefined();
    expect(view.cancel).toBeFalsy();
    expect(describeEncryption(state(), { offline: true })).toBeNull();
    expect(describeEncryption(state({ blocked: 'e2ee_active' }), { offline: true })).toBeNull();
  });

  it('can be turned on where it is off', () => {
    expect(describeEncryption(state())).toMatchObject({
      state: 'Off',
      text: 'Your notes are stored readable on the server',
      action: 'turn_on',
      label: 'Turn on',
    });
  });

  it('can be turned off where it is on, also with notes that do not decrypt', () => {
    const off = { state: 'On', action: 'turn_off', label: 'Turn off' };
    expect(describeEncryption(state({ encrypted: true }))).toMatchObject(off);
    expect(describeEncryption(state({ encrypted: true, undecryptable: 1 }))).toMatchObject(off);
    expect(describeEncryption(state({ encrypted: true, blocked: 'e2ee_newer_version' })).action).toBeUndefined();
    expect(encryptionWarning(state({ undecryptable: 1 })).action).toBeUndefined();
  });

  it('reads a recovery code like the backend', () => {
    const code = '01AB-CDEF-GHJK-MNPQ-RSTV-WXYZ';
    expect(normalizeCode('oiab cdef ghjk mnpq rstv wxyz')).toBe(normalizeCode(code));
    expect(normalizeCode('0LAB-CDEF-GHJK-MNPQ-RSTV-WXY')).not.toBe(normalizeCode(code));
  });

  it('has a text for every question', () => {
    const text = 'Backend says why.';
    for (const [ask, title, button, danger] of [
      ['replace_leftover', 'Replace old encrypted notes?', 'Delete and turn on', true],
      ['skip_missing_images', 'Continue without these images?', 'Continue without them', false],
      ['delete_unproven', 'Delete the unfinished copy?', 'Delete copy', true],
      ['only_here', 'Cancel only on this computer?', 'Cancel here', true],
    ]) {
      const question = questionText({ ask, text }, 'work');
      expect(question).toMatchObject({ title, confirmText: button });
      expect(!!question.danger).toBe(danger);
      expect(question.message).toContain('Backend says why');
    }
  });

  it('tells to try the passphrase before deleting anything by hand', () => {
    const { message } = questionText({ ask: 'only_here', text: 'Network error: timed out' }, 'work');
    expect(message).toContain('The server could not be reached, so the encrypted copy can’t be deleted now.');
    const [passphrase, folders] = [message.indexOf('enter it first'), message.indexOf('“work-e2ee”')];
    expect(passphrase).toBeGreaterThan(0);
    expect(folders).toBeGreaterThan(passphrase);
    expect(message).toContain('Only if the app then says that the other device hasn’t finished encrypting yet');
    expect(message).toContain('“work-e2ee-assets”');
  });
});

describe('while encryption is being turned off', () => {
  const job = (over) =>
    state({
      encrypted: true,
      migration: { off: true, running: true, phase: 'COPY', done: 0, total: 0, error: null, ask: null, ...over },
    });

  it('counts files and has a short form for the footer', () => {
    const seen = (over) => {
      const view = describeEncryption(job(over));
      expect(view).toMatchObject({ state: 'On', title: 'Turning off encryption', paused: true });
      expect(view.text).toBe('You can keep writing. New changes are uploaded when this is done.');
      expect(view.action).toBeUndefined();
      return [view.progress, view.short, view.cancel];
    };
    expect(seen({ phase: 'SOURCE' })).toEqual(['Reading the encrypted notes', 'Decrypting…', true]);
    expect(seen({ phase: 'COPY' })).toEqual(['Decrypting files', 'Decrypting…', true]);
    const counted = { done: 120, total: 340 };
    expect(seen({ phase: 'COPY', ...counted })).toEqual(['Decrypting 120 of 340 files', 'Decrypting 120 of 340', true]);
    expect(seen({ phase: 'VERIFY', ...counted })).toEqual(['Checking 120 of 340 files', 'Checking 120 of 340', true]);
    expect(seen({ phase: 'PUBLISH' })).toEqual(['Removing the encrypted copy', 'Finishing…', false]);
  });

  it('names the reason of a stop and what helps, while sync goes on', () => {
    for (const [error, text] of [
      ['Network error: timed out', 'The server could not be reached. Try again once it answers.'],
      [
        'Invalid credentials',
        'The username or password is wrong. Enter the current password under Connection, then try again.',
      ],
      [
        'WebDAV error: PUT http://nas/notes-assets/a.png: 423 Locked',
        'The server has locked a file. Try again in a few minutes.',
      ],
      [
        'WebDAV error: PUT http://nas/notes/a.json: 507 Insufficient Storage',
        'The server has no space left. The readable copy needs as much space again as your notes and images. Free some space, then try again.',
      ],
      [
        'The server redirects to https://nas.example/dav.',
        'The server redirects to https://nas.example/dav. Enter that address under Connection, then turn off encryption again.',
      ],
      [
        'These files on the server can\'t be read: "A".',
        'These files on the server can\'t be read: "A". Check them there, then try again.',
      ],
      [
        'Storage error: local.json: No space left on device (os error 28)',
        'The disk is full. Free some space on this computer, then try again.',
      ],
      [
        'Another device keeps changing notes. Try again in a moment.',
        'Another device keeps changing notes. Try again in a moment.',
      ],
    ]) {
      const view = describeEncryption(job({ running: false, error }));
      expect(view).toMatchObject({
        state: 'On',
        title: 'Encryption is still on',
        text,
        action: 'retry_off',
        label: 'Try again',
        cancel: true,
        paused: false,
      });
      expect(view.progress).toBeUndefined();
    }
  });

  it('is not shown in offline mode, there is nothing left to finish', () => {
    expect(describeEncryption(job({ running: false, error: 'Network error: x' }), { offline: true })).toBeNull();
  });
});
