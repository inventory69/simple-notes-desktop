/**
 * Texts for the state from `e2ee_status` (reasons: `AppError::e2ee_why` in error.rs).
 * Turning encryption on and off stays in the Android app.
 */
const BLOCKED = {
  e2ee_active: {
    text: 'This sync folder is end-to-end encrypted. Enter the passphrase or the recovery code to sync on this computer.',
    action: 'unlock',
    label: 'Unlock',
  },
  e2ee_marker_gone: {
    text: 'The encryption file e2ee.json is missing on the server. Was encryption turned off on another device?',
    action: 'leave',
    label: 'Sync without encryption',
  },
  e2ee_newer_version: {
    text: 'This sync folder uses a newer encryption format. Update the app to sync.',
  },
};

/** What the user has to know or do, `null` if sync just runs. */
export function encryptionWarning({ blocked, undecryptable }) {
  if (blocked) {
    const reason = BLOCKED[blocked] ?? { text: 'This sync folder is end-to-end encrypted.' };
    return { title: 'Sync is paused', paused: true, ...reason };
  }
  if (!undecryptable) return null;
  const notes = undecryptable === 1 ? '1 note' : `${undecryptable} notes`;
  return {
    title: `${notes} can’t be decrypted`,
    text: 'The files on the server and any local copies stay unchanged. Check the activity log for details.',
  };
}

/** The same for the settings, where the normal state is shown too. */
export function describeEncryption(status) {
  const warning = encryptionWarning(status);
  if (warning) return { ...warning, state: status.encrypted ? 'On' : '' };
  return status.encrypted
    ? { state: 'On', text: 'Notes, folders and images are encrypted before they are uploaded' }
    : { state: 'Off', text: 'Turn it on in the Android app, then unlock this computer here' };
}
